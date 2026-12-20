//! Webhook PR/MR changed-files API 回退：当平台 payload 不含文件列表且任务启用
//! `webhook_fetch_files` 时，服务端按平台 API 拉取变更路径后再执行路径过滤。
//! 失败必须返回错误并由调用方 fail-closed（503），不得带着缺失路径放行。

use reqwest::blocking::Client;
use reqwest::header::{HeaderMap, HeaderValue, ACCEPT, USER_AGENT};
use reqwest::redirect::Policy;
use serde_json::{Map, Value};
use std::env;
use std::io::Read;
use std::time::Duration;

const MAX_RESPONSE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_GITHUB_PAGES: usize = 10;

fn filter_nonempty(filter: Option<&Value>, key: &str) -> bool {
    filter
        .and_then(|f| f.get(key))
        .and_then(Value::as_array)
        .is_some_and(|arr| !arr.is_empty())
}

pub fn should_fetch(
    filter: Option<&Value>,
    spec: Option<&Map<String, Value>>,
    existing_paths: &[String],
) -> bool {
    let Some(spec) = spec else {
        return false;
    };
    if spec.get("webhook_fetch_files").and_then(Value::as_bool) != Some(true) {
        return false;
    }
    if !existing_paths.is_empty() {
        return false;
    }
    filter_nonempty(filter, "paths") || filter_nonempty(filter, "exclude_paths")
}

fn encode_component(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn api_base(spec: &Map<String, Value>, default: &str) -> Result<String, String> {
    let raw = spec
        .get("webhook_api_base")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(|| {
            env::var("OKRON_WEBHOOK_API_BASE")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| default.to_string());
    if !(raw.starts_with("http://") || raw.starts_with("https://")) {
        return Err("webhook API base must start with http:// or https://".to_string());
    }
    Ok(raw.trim_end_matches('/').to_string())
}

fn api_token(spec: &Map<String, Value>) -> Result<String, String> {
    let env_name = spec
        .get("webhook_api_token_env")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("OKRON_WEBHOOK_API_TOKEN");
    match env::var(env_name) {
        Ok(v) if !v.trim().is_empty() => Ok(v.trim().to_string()),
        _ => Err(format!(
            "webhook files API token missing: set environment variable {env_name}"
        )),
    }
}

fn http_client() -> Result<Client, String> {
    Client::builder()
        .timeout(Duration::from_secs(10))
        .redirect(Policy::none())
        .build()
        .map_err(|e| format!("cannot build webhook files API client: {e}"))
}

fn get_json(client: &Client, url: &str, headers: &[(&str, String)]) -> Result<Value, String> {
    let mut map = HeaderMap::new();
    map.insert(ACCEPT, HeaderValue::from_static("application/json"));
    map.insert(
        USER_AGENT,
        HeaderValue::from_static(concat!("okron/", env!("CARGO_PKG_VERSION"))),
    );
    for (k, v) in headers {
        if let (Ok(name), Ok(val)) = (
            reqwest::header::HeaderName::from_bytes(k.as_bytes()),
            HeaderValue::from_str(v),
        ) {
            map.insert(name, val);
        }
    }
    let resp = client.get(url).headers(map).send().map_err(|e| {
        if e.is_timeout() {
            "webhook files API request timed out".to_string()
        } else {
            format!("webhook files API request failed: {e}")
        }
    })?;
    let status = resp.status().as_u16();
    if !(200..300).contains(&status) {
        return Err(format!("webhook files API returned HTTP {status}"));
    }
    let mut text = String::new();
    resp.take(MAX_RESPONSE_BYTES + 1)
        .read_to_string(&mut text)
        .map_err(|e| format!("webhook files API body read failed: {e}"))?;
    if text.len() as u64 > MAX_RESPONSE_BYTES {
        return Err("webhook files API response too large".to_string());
    }
    serde_json::from_str::<Value>(&text)
        .map_err(|e| format!("webhook files API returned invalid JSON: {e}"))
}

fn string_at(v: &Value, ptr: &str) -> Option<String> {
    v.pointer(ptr)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn u64_at(v: &Value, ptr: &str) -> Option<u64> {
    v.pointer(ptr).and_then(Value::as_u64).or_else(|| {
        v.pointer(ptr)
            .and_then(Value::as_str)
            .and_then(|s| s.trim().parse::<u64>().ok())
    })
}

fn parse_github_paths(items: &[Value]) -> Vec<String> {
    let mut out = Vec::new();
    for item in items {
        for key in ["filename", "previous_filename"] {
            if let Some(s) = item
                .get(key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                out.push(s.to_string());
            }
        }
    }
    out
}

fn fetch_github(payload: &Value, spec: &Map<String, Value>) -> Result<Vec<String>, String> {
    if payload.get("pull_request").is_none() {
        return Err("GitHub payload has no pull_request object".to_string());
    }
    let number = u64_at(payload, "/pull_request/number")
        .or_else(|| u64_at(payload, "/number"))
        .or_else(|| u64_at(payload, "/issue/number"))
        .ok_or_else(|| "GitHub payload has no pull request number".to_string())?;
    let full_name = string_at(payload, "/repository/full_name")
        .or_else(|| string_at(payload, "/pull_request/base/repo/full_name"))
        .or_else(|| string_at(payload, "/pull_request/head/repo/full_name"))
        .ok_or_else(|| "GitHub payload has no repository full_name".to_string())?;
    let Some((owner, repo)) = full_name.split_once('/') else {
        return Err("GitHub repository full_name is invalid".to_string());
    };
    if owner.is_empty() || repo.is_empty() || repo.contains('/') {
        return Err("GitHub repository full_name is invalid".to_string());
    }
    let token = api_token(spec)?;
    let base = api_base(spec, "https://api.github.com")?;
    let client = http_client()?;
    let mut paths = Vec::new();
    for page in 1..=MAX_GITHUB_PAGES {
        let url = format!(
            "{base}/repos/{}/{}/pulls/{number}/files?per_page=100&page={page}",
            encode_component(owner),
            encode_component(repo),
        );
        let val = get_json(
            &client,
            &url,
            &[
                ("Authorization", format!("Bearer {token}")),
                ("X-GitHub-Api-Version", "2022-11-28".to_string()),
                ("Accept", "application/vnd.github+json".to_string()),
            ],
        )?;
        let Some(items) = val.as_array() else {
            return Err("GitHub files API response is not an array".to_string());
        };
        for item in items {
            let valid = item
                .get("filename")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty())
                && item
                    .get("previous_filename")
                    .is_none_or(|v| v.is_null() || v.as_str().is_some());
            if !valid {
                return Err("GitHub files API returned a malformed file entry".to_string());
            }
        }
        paths.extend(parse_github_paths(items));
        if items.len() < 100 {
            break;
        }
        if page == MAX_GITHUB_PAGES {
            return Err(format!(
                "GitHub changed files exceed {} entries; refusing partial path filter",
                MAX_GITHUB_PAGES * 100
            ));
        }
    }
    Ok(paths)
}

fn parse_gitlab_paths(val: &Value) -> Vec<String> {
    let mut out = Vec::new();
    for key in ["changes", "diffs", "files"] {
        let Some(items) = val.get(key).and_then(Value::as_array) else {
            continue;
        };
        for item in items {
            for field in ["new_path", "old_path", "path"] {
                if let Some(s) = item
                    .get(field)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    out.push(s.to_string());
                }
            }
        }
    }
    out
}

fn fetch_gitlab(payload: &Value, spec: &Map<String, Value>) -> Result<Vec<String>, String> {
    let iid = u64_at(payload, "/object_attributes/iid")
        .or_else(|| u64_at(payload, "/merge_request/iid"))
        .or_else(|| u64_at(payload, "/iid"))
        .ok_or_else(|| "GitLab payload has no merge request iid".to_string())?;
    let project = string_at(payload, "/project/path_with_namespace")
        .or_else(|| string_at(payload, "/project/path"))
        .or_else(|| u64_at(payload, "/project/id").map(|n| n.to_string()))
        .ok_or_else(|| "GitLab payload has no project identifier".to_string())?;
    let token = api_token(spec)?;
    let base = api_base(spec, "https://gitlab.com/api/v4")?;
    let client = http_client()?;
    let url = format!(
        "{base}/projects/{}/merge_requests/{iid}/changes",
        encode_component(&project)
    );
    let val = get_json(&client, &url, &[("PRIVATE-TOKEN", token)])?;
    let changes = val
        .get("changes")
        .and_then(Value::as_array)
        .or_else(|| val.get("diffs").and_then(Value::as_array))
        .ok_or_else(|| "GitLab changes API response has no changes array".to_string())?;
    for item in changes {
        if !item.is_object() {
            return Err("GitLab changes API returned a malformed change entry".to_string());
        }
    }
    Ok(parse_gitlab_paths(&val))
}

pub fn fetch_changed_paths(
    source: &str,
    payload: &Map<String, Value>,
    spec: &Map<String, Value>,
) -> Result<Vec<String>, String> {
    let value = Value::Object(payload.clone());
    match source {
        "github" => fetch_github(&value, spec),
        "gitlab" => fetch_gitlab(&value, spec),
        other => Err(format!(
            "webhook_fetch_files is not supported for webhook_source {other:?}"
        )),
    }
}

pub fn parse_response_for_test(source: &str, val: &Value) -> Vec<String> {
    match source {
        "github" => val
            .as_array()
            .map(|arr| parse_github_paths(arr))
            .unwrap_or_default(),
        "gitlab" => parse_gitlab_paths(val),
        _ => Vec::new(),
    }
}
