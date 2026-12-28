//! MCP HTTP 上游 OAuth 2.0：令牌缓存、刷新、客户端凭据与 PKCE 登录流程。

use crate::core;
use reqwest::blocking::Client;
use reqwest::redirect::Policy;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::Command;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone)]
pub struct LoginOptions {
    pub client_secret: Option<String>,
    pub refresh_token: Option<String>,
    pub no_browser: bool,
}

fn now_epoch() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn b64url(data: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    let mut i = 0usize;
    while i < data.len() {
        let b0 = data[i] as u32;
        let b1 = if i + 1 < data.len() {
            data[i + 1] as u32
        } else {
            0
        };
        let b2 = if i + 2 < data.len() {
            data[i + 2] as u32
        } else {
            0
        };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        if i + 1 < data.len() {
            out.push(TABLE[((n >> 6) & 63) as usize] as char);
        }
        if i + 2 < data.len() {
            out.push(TABLE[(n & 63) as usize] as char);
        }
        i += 3;
    }
    out
}

fn url_encode(text: &str) -> String {
    let mut out = String::new();
    for b in text.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(v) = u8::from_str_radix(&text[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(if bytes[i] == b'+' { b' ' } else { bytes[i] });
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn cache_path(server: &str) -> std::path::PathBuf {
    core::home()
        .join("secrets")
        .join(format!("{server}.oauth.json"))
}

fn load_cache(server: &str) -> Map<String, Value> {
    match core::read_json(&cache_path(server)) {
        Some(Value::Object(map)) => map,
        _ => Map::new(),
    }
}

fn save_cache(server: &str, cache: &Map<String, Value>) -> Result<(), String> {
    let _ = core::ensure_dirs();
    core::write_json(&cache_path(server), cache).map_err(|e| {
        format!(
            "cannot write OAuth token cache {}: {e}",
            cache_path(server).display()
        )
    })
}

pub fn clear_cache(server: &str) -> Result<(), String> {
    let path = cache_path(server);
    if path.exists() {
        std::fs::remove_file(&path)
            .map_err(|e| format!("cannot remove {}: {e}", path.display()))?;
    }
    Ok(())
}

fn http_client() -> Result<Client, String> {
    Client::builder()
        .timeout(Duration::from_secs(20))
        .redirect(Policy::none())
        .build()
        .map_err(|e| format!("cannot build HTTP client: {e}"))
}

fn is_loopback_host(host: &str) -> bool {
    let h = host.trim().trim_matches(['[', ']']).to_ascii_lowercase();
    if h == "localhost" || h == "127.0.0.1" || h == "::1" {
        return true;
    }
    h.parse::<std::net::IpAddr>()
        .is_ok_and(|ip| ip.is_loopback())
}

fn is_private_or_special_host(host: &str) -> bool {
    let h = host.trim().trim_matches(['[', ']']).to_ascii_lowercase();
    if h == "localhost" {
        return true;
    }
    let Ok(ip) = h.parse::<std::net::IpAddr>() else {
        return false;
    };
    match ip {
        std::net::IpAddr::V4(v4) => {
            v4.is_loopback() || v4.is_private() || v4.is_link_local() || v4.is_unspecified()
        }
        std::net::IpAddr::V6(v6) => {
            let seg0 = v6.segments()[0];
            v6.is_loopback()
                || v6.is_unspecified()
                || (seg0 & 0xfe00) == 0xfc00
                || (seg0 & 0xffc0) == 0xfe80
        }
    }
}

fn url_is_loopback(url: &str) -> bool {
    reqwest::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(is_loopback_host))
        .unwrap_or(false)
}

fn validate_oauth_endpoint(
    raw_url: &str,
    source_is_loopback: bool,
    label: &str,
) -> Result<reqwest::Url, String> {
    let parsed = reqwest::Url::parse(raw_url)
        .map_err(|e| format!("invalid {label} URL {raw_url:?}: {e}"))?;
    let host = parsed
        .host_str()
        .ok_or_else(|| format!("{label} URL missing host: {raw_url:?}"))?;
    match parsed.scheme() {
        "https" => {}
        "http" if is_loopback_host(host) => {}
        other => {
            return Err(format!(
                "{label} URL scheme {other:?} rejected (non-loopback OAuth endpoints must use https://)"
            ));
        }
    }
    if !source_is_loopback && is_private_or_special_host(host) {
        return Err(format!(
            "{label} URL {raw_url:?} rejected: non-loopback server cannot redirect OAuth discovery to private/loopback host"
        ));
    }
    Ok(parsed)
}

fn fetch_json(url: &str) -> Result<Value, String> {
    let client = http_client()?;
    let resp = client
        .get(url)
        .header("Accept", "application/json")
        .send()
        .map_err(|e| format!("GET {url} failed: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("GET {url} returned HTTP {}", resp.status()));
    }
    resp.json::<Value>()
        .map_err(|e| format!("invalid JSON from {url}: {e}"))
}

fn discover(issuer: &str, source_is_loopback: bool) -> Result<(String, Option<String>), String> {
    validate_oauth_endpoint(issuer, source_is_loopback, "OAuth issuer")?;
    let base = issuer.trim_end_matches('/');
    let candidates = [
        format!("{base}/.well-known/oauth-authorization-server"),
        format!("{base}/.well-known/openid-configuration"),
    ];
    let mut last_err = String::new();
    for url in candidates {
        match fetch_json(&url) {
            Ok(meta) => {
                if let Some(meta_issuer) = meta
                    .get("issuer")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    if meta_issuer.trim_end_matches('/') != base {
                        last_err = format!(
                            "OAuth metadata {url} issuer mismatch (got {meta_issuer:?}, expected {base:?})"
                        );
                        continue;
                    }
                }
                let token_url = meta
                    .get("token_endpoint")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| format!("OAuth metadata {url} missing token_endpoint"))?;
                validate_oauth_endpoint(token_url, source_is_loopback, "token_endpoint")?;
                let auth_url = match meta
                    .get("authorization_endpoint")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    Some(a) => {
                        validate_oauth_endpoint(a, source_is_loopback, "authorization_endpoint")?;
                        Some(a.to_string())
                    }
                    None => None,
                };
                return Ok((token_url.to_string(), auth_url));
            }
            Err(err) => last_err = err,
        }
    }
    Err(format!(
        "OAuth metadata discovery failed for {issuer}: {last_err}"
    ))
}

type DiscoveredEndpoints = (String, Option<String>);

fn discovery_cache() -> &'static Mutex<HashMap<String, (Instant, DiscoveredEndpoints)>> {
    static CACHE: OnceLock<Mutex<HashMap<String, (Instant, DiscoveredEndpoints)>>> =
        OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn cache_get(key: &str) -> Option<DiscoveredEndpoints> {
    let guard = discovery_cache().lock().ok()?;
    let (at, value) = guard.get(key)?;
    if at.elapsed() <= Duration::from_secs(3600) {
        Some(value.clone())
    } else {
        None
    }
}

fn cache_put(key: &str, value: &DiscoveredEndpoints) {
    if let Ok(mut guard) = discovery_cache().lock() {
        guard.insert(key.to_string(), (Instant::now(), value.clone()));
    }
}

fn cached_discover(issuer: &str, source_is_loopback: bool) -> Result<DiscoveredEndpoints, String> {
    let key = format!("issuer:{issuer}:lb={source_is_loopback}");
    if let Some(v) = cache_get(&key) {
        return Ok(v);
    }
    let v = discover(issuer, source_is_loopback)?;
    cache_put(&key, &v);
    Ok(v)
}

fn url_origin(server_url: &str) -> Option<String> {
    let parsed = reqwest::Url::parse(server_url).ok()?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return None;
    }
    let mut base = parsed;
    base.set_path("");
    base.set_query(None);
    base.set_fragment(None);
    Some(base.as_str().trim_end_matches('/').to_string())
}

/// 从 `WWW-Authenticate: Bearer resource_metadata="..."` 提取参数（支持引号转义/token）。
fn auth_param(header: &str, key: &str) -> Option<String> {
    let lower = header.to_ascii_lowercase();
    let key_lower = key.to_ascii_lowercase();
    let mut search = 0usize;
    while let Some(rel) = lower[search..].find(&key_lower) {
        let idx = search + rel;
        let before_ok = idx == 0 || !lower.as_bytes()[idx - 1].is_ascii_alphanumeric();
        let after_key = idx + key_lower.len();
        let rest = header[after_key..].trim_start();
        if before_ok && rest.starts_with('=') {
            let val = rest[1..].trim_start();
            if let Some(stripped) = val.strip_prefix('"') {
                let mut out = String::new();
                let mut esc = false;
                for ch in stripped.chars() {
                    if esc {
                        out.push(ch);
                        esc = false;
                    } else if ch == '\\' {
                        esc = true;
                    } else if ch == '"' {
                        return Some(out);
                    } else {
                        out.push(ch);
                    }
                }
            } else {
                let token: String = val
                    .chars()
                    .take_while(|c| !c.is_whitespace() && *c != ',')
                    .collect();
                if !token.is_empty() {
                    return Some(token);
                }
            }
        }
        search = after_key;
    }
    None
}

fn resource_metadata_from_header(server_url: &str, source_is_loopback: bool) -> Option<String> {
    let client = Client::builder()
        .timeout(Duration::from_secs(5))
        .redirect(Policy::none())
        .build()
        .ok()?;
    let resp = client
        .get(server_url)
        .header("Accept", "application/json")
        .send()
        .ok()?;
    let header = resp
        .headers()
        .get("www-authenticate")
        .and_then(|v| v.to_str().ok())?;
    let raw = auth_param(header, "resource_metadata")?;
    let base = reqwest::Url::parse(server_url).ok()?;
    let resolved = base.join(&raw).ok()?;
    validate_oauth_endpoint(resolved.as_str(), source_is_loopback, "resource_metadata")
        .ok()
        .map(|u| u.to_string())
}

fn discover_resource_issuer(server_url: &str, source_is_loopback: bool) -> Result<String, String> {
    let origin =
        url_origin(server_url).ok_or_else(|| format!("invalid HTTP MCP url {server_url:?}"))?;
    let parsed = reqwest::Url::parse(server_url).map_err(|e| e.to_string())?;
    let path = parsed.path().trim_end_matches('/');
    let mut candidates = Vec::new();
    if let Some(meta_url) = resource_metadata_from_header(server_url, source_is_loopback) {
        candidates.push(meta_url);
    }
    if !path.is_empty() && path != "/" {
        candidates.push(format!(
            "{origin}/.well-known/oauth-protected-resource{path}"
        ));
    }
    candidates.push(format!("{origin}/.well-known/oauth-protected-resource"));
    candidates.dedup();
    let mut last_err = String::new();
    for url in candidates {
        if let Err(err) = validate_oauth_endpoint(&url, source_is_loopback, "resource_metadata") {
            last_err = err;
            continue;
        }
        match fetch_json(&url) {
            Ok(meta) => {
                if let Some(resource) = meta
                    .get("resource")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    let norm_res = resource.trim_end_matches('/');
                    if norm_res != server_url.trim_end_matches('/')
                        && norm_res != origin.trim_end_matches('/')
                    {
                        last_err =
                            format!("resource metadata {url} resource mismatch (got {norm_res:?})");
                        continue;
                    }
                }
                let issuer = meta
                    .get("authorization_servers")
                    .and_then(Value::as_array)
                    .and_then(|arr| arr.iter().find_map(Value::as_str))
                    .or_else(|| meta.get("authorization_server").and_then(Value::as_str))
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                if let Some(issuer) = issuer {
                    validate_oauth_endpoint(issuer, source_is_loopback, "authorization_server")?;
                    return Ok(issuer.to_string());
                }
                last_err = format!("resource metadata {url} missing authorization_servers");
            }
            Err(err) => last_err = err,
        }
    }
    Err(format!(
        "OAuth protected resource metadata discovery failed for {server_url}: {last_err}"
    ))
}

fn auto_discover(server: &str, server_url: &str) -> Result<DiscoveredEndpoints, String> {
    let source_is_loopback = url_is_loopback(server_url);
    validate_oauth_endpoint(server_url, source_is_loopback, "MCP server")?;
    let key = format!("auto:{server}:{server_url}");
    if let Some(v) = cache_get(&key) {
        return Ok(v);
    }
    let mut errors = Vec::new();
    let mut issuers = Vec::new();
    match discover_resource_issuer(server_url, source_is_loopback) {
        Ok(issuer) => issuers.push(issuer),
        Err(err) => errors.push(err),
    }
    if let Some(origin) = url_origin(server_url) {
        if !issuers.contains(&origin) {
            issuers.push(origin);
        }
    }
    for issuer in issuers {
        match cached_discover(&issuer, source_is_loopback) {
            Ok(value) => {
                cache_put(&key, &value);
                core::append_log(json!({
                    "kind": "oauth",
                    "action": "discovered",
                    "server": server,
                    "issuer": issuer,
                    "has_authorization_endpoint": value.1.is_some(),
                }));
                return Ok(value);
            }
            Err(err) => errors.push(err),
        }
    }
    let joined = errors.join("; ");
    core::append_log(json!({
        "kind": "oauth",
        "action": "discovery_failed",
        "server": server,
        "error": core::truncate_head_chars(&joined, 200),
    }));
    Err(format!(
        "OAuth metadata auto-discovery failed for server {server:?}: {joined}"
    ))
}

struct OAuthSettings {
    token_url: String,
    authorization_url: Option<String>,
    client_id: String,
    scopes: String,
    redirect_uri: Option<String>,
}

fn settings(server: &str, spec: &Map<String, Value>) -> Result<OAuthSettings, String> {
    let oauth = spec
        .get("oauth")
        .and_then(Value::as_object)
        .ok_or_else(|| format!("server {server:?} has no oauth config"))?;
    let issuer = oauth
        .get("issuer")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let mut token_url = oauth
        .get("token_url")
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let mut authorization_url = oauth
        .get("authorization_url")
        .and_then(Value::as_str)
        .map(ToString::to_string);
    if token_url.is_none() || (authorization_url.is_none() && oauth.get("issuer").is_some()) {
        let discovered = if let Some(issuer_url) = issuer {
            cached_discover(issuer_url, url_is_loopback(issuer_url))
        } else if let Some(server_url) = spec.get("url").and_then(Value::as_str) {
            auto_discover(server, server_url)
        } else {
            Err(format!(
                "server {server:?} oauth config missing token_url and issuer/url for discovery"
            ))
        };
        match discovered {
            Ok((t, a)) => {
                if token_url.is_none() {
                    token_url = Some(t);
                }
                if authorization_url.is_none() {
                    authorization_url = a;
                }
            }
            Err(err) => {
                if token_url.is_none() {
                    return Err(format!(
                        "server {server:?} oauth config missing token_url ({err})"
                    ));
                }
            }
        }
    }
    let token_url = token_url.ok_or_else(|| {
        format!("server {server:?} oauth config missing token_url (or discovery failed)")
    })?;
    let client_id = oauth
        .get("client_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("server {server:?} oauth config missing client_id"))?
        .to_string();
    let scopes = match oauth.get("scopes") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(" "),
        _ => String::new(),
    };
    Ok(OAuthSettings {
        token_url,
        authorization_url,
        client_id,
        scopes,
        redirect_uri: oauth
            .get("redirect_uri")
            .and_then(Value::as_str)
            .map(ToString::to_string),
    })
}

fn post_token(token_url: &str, params: &[(String, String)]) -> Result<Map<String, Value>, String> {
    let client = http_client()?;
    let resp = client
        .post(token_url)
        .header("Accept", "application/json")
        .form(params)
        .send()
        .map_err(|e| format!("POST {token_url} failed: {e}"))?;
    let status = resp.status();
    let text = resp.text().unwrap_or_default();
    if !status.is_success() {
        return Err(format!(
            "OAuth token endpoint returned HTTP {status}: {}",
            core::truncate_head_chars(text.trim(), 300)
        ));
    }
    let val: Value =
        serde_json::from_str(&text).map_err(|e| format!("invalid token response JSON: {e}"))?;
    let obj = val
        .as_object()
        .cloned()
        .ok_or_else(|| "token response is not a JSON object".to_string())?;
    if obj
        .get("access_token")
        .and_then(Value::as_str)
        .unwrap_or("")
        .is_empty()
    {
        return Err("token response missing access_token".to_string());
    }
    Ok(obj)
}

fn merge_token_cache(
    server: &str,
    settings: &OAuthSettings,
    token: &Map<String, Value>,
    client_secret: Option<&str>,
) -> Result<(), String> {
    let mut cache = load_cache(server);
    for key in ["access_token", "refresh_token", "token_type", "scope"] {
        if let Some(v) = token.get(key).and_then(Value::as_str) {
            if !v.is_empty() {
                cache.insert(key.to_string(), json!(v));
            }
        }
    }
    let expires_in = token
        .get("expires_in")
        .and_then(|v| v.as_f64().or_else(|| v.as_i64().map(|n| n as f64)))
        .unwrap_or(3600.0);
    cache.insert(
        "expires_at".to_string(),
        json!(now_epoch() + expires_in as i64),
    );
    cache.insert("token_url".to_string(), json!(settings.token_url));
    cache.insert("client_id".to_string(), json!(settings.client_id));
    if let Some(secret) = client_secret {
        if !secret.is_empty() {
            cache.insert("client_secret".to_string(), json!(secret));
        }
    }
    if !settings.scopes.is_empty() {
        cache.insert("scope".to_string(), json!(settings.scopes));
    }
    save_cache(server, &cache)
}

fn refresh(
    server: &str,
    settings: &OAuthSettings,
    cache: &Map<String, Value>,
) -> Result<String, String> {
    let Some(refresh_token) = cache.get("refresh_token").and_then(Value::as_str) else {
        return Err(format!(
            "OAuth token for server {server:?} is expired and has no refresh_token; run `okron mcp oauth {server}`"
        ));
    };
    let client_secret = cache
        .get("client_secret")
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let mut params: Vec<(String, String)> = vec![
        ("grant_type".to_string(), "refresh_token".to_string()),
        ("refresh_token".to_string(), refresh_token.to_string()),
        ("client_id".to_string(), settings.client_id.clone()),
    ];
    if let Some(ref secret) = client_secret {
        if !secret.is_empty() {
            params.push(("client_secret".to_string(), secret.clone()));
        }
    }
    let token = match post_token(&settings.token_url, &params) {
        Ok(t) => t,
        Err(err) => {
            core::append_log(json!({
                "kind": "oauth",
                "action": "refresh_failed",
                "server": server,
                "error": core::truncate_head_chars(&err, 200),
            }));
            return Err(err);
        }
    };
    merge_token_cache(server, settings, &token, client_secret.as_deref())?;
    Ok(token
        .get("access_token")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string())
}

fn pinned_refresh_settings(
    server: &str,
    spec: &Map<String, Value>,
    cache: &Map<String, Value>,
) -> Result<OAuthSettings, String> {
    // 刷新优先使用显式配置或已缓存的 token_url，避免过期时重跑未授信自动发现。
    let oauth_obj = spec.get("oauth").and_then(Value::as_object);
    let explicit_token_url = oauth_obj
        .and_then(|o| o.get("token_url"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let cached_token_url = cache
        .get("token_url")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    if let Some(pinned_token_url) = explicit_token_url.or(cached_token_url) {
        let source_lb = spec
            .get("url")
            .and_then(Value::as_str)
            .or_else(|| {
                oauth_obj
                    .and_then(|o| o.get("issuer"))
                    .and_then(Value::as_str)
            })
            .map(url_is_loopback)
            .unwrap_or_else(|| url_is_loopback(pinned_token_url));
        validate_oauth_endpoint(pinned_token_url, source_lb, "token_url")?;
        let client_id = oauth_obj
            .and_then(|o| o.get("client_id"))
            .and_then(Value::as_str)
            .or_else(|| cache.get("client_id").and_then(Value::as_str))
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("server {server:?} oauth config missing client_id"))?
            .to_string();
        let scopes = oauth_obj
            .and_then(|o| o.get("scopes"))
            .map(|v| match v {
                Value::String(s) => s.clone(),
                Value::Array(arr) => arr
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(" "),
                _ => String::new(),
            })
            .unwrap_or_default();
        return Ok(OAuthSettings {
            token_url: pinned_token_url.to_string(),
            authorization_url: None,
            client_id,
            scopes,
            redirect_uri: None,
        });
    }
    settings(server, spec)
}

/// 返回可用于 HTTP MCP 上游的 Bearer access token；过期时自动 refresh。
pub fn bearer_token(server: &str, spec: &Map<String, Value>) -> Result<String, String> {
    // 多个 Hub 进程共享同一缓存时，用文件锁串行化“检查过期 -> refresh -> 写回”。
    let _guard = core::file_lock(&format!("oauth-{server}"));
    let cache = load_cache(server);
    let expires_at = cache.get("expires_at").and_then(Value::as_i64).unwrap_or(0);
    let access = cache
        .get("access_token")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    if let Some(token) = access {
        if expires_at == 0 || expires_at > now_epoch() + 30 {
            return Ok(token);
        }
    }
    if cache
        .get("refresh_token")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty())
    {
        let settings = pinned_refresh_settings(server, spec, &cache)?;
        return refresh(server, &settings, &cache);
    }
    Err(format!(
        "OAuth access token missing or expired for server {server:?}; run `okron mcp oauth {server}`"
    ))
}

/// 收到 HTTP `401` 时加锁强制刷新 Bearer token；若其他进程已刷新出新令牌则直接复用。
pub fn force_refresh_bearer_token(
    server: &str,
    spec: &Map<String, Value>,
    stale_token: Option<&str>,
) -> Result<String, String> {
    let _guard = core::file_lock(&format!("oauth-{server}"));
    let cache = load_cache(server);
    let expires_at = cache.get("expires_at").and_then(Value::as_i64).unwrap_or(0);
    if let Some(current) = cache
        .get("access_token")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        if stale_token.is_some_and(|old| old != current)
            && (expires_at == 0 || expires_at > now_epoch() + 30)
        {
            return Ok(current.to_string());
        }
    }
    if cache
        .get("refresh_token")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty())
    {
        let settings = pinned_refresh_settings(server, spec, &cache)?;
        return refresh(server, &settings, &cache);
    }
    Err(format!(
        "OAuth access token rejected (401) and has no refresh_token for server {server:?}; run `okron mcp oauth {server}`"
    ))
}

fn pkce_pair() -> Result<(String, String), String> {
    let mut rnd = [0u8; 48];
    getrandom::getrandom(&mut rnd)
        .map_err(|e| format!("RNG error generating PKCE verifier: {e}"))?;
    let verifier = b64url(&rnd);
    let challenge = b64url(&Sha256::digest(verifier.as_bytes()));
    Ok((verifier, challenge))
}

fn random_state() -> Result<String, String> {
    let mut rnd = [0u8; 16];
    getrandom::getrandom(&mut rnd).map_err(|e| format!("RNG error generating OAuth state: {e}"))?;
    Ok(hex::encode(rnd))
}

fn open_browser(url: &str) {
    if url.starts_with('-') {
        return;
    }
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return;
    };
    let ok_scheme = match parsed.scheme() {
        "https" => true,
        "http" => parsed.host_str().is_some_and(is_loopback_host),
        _ => false,
    };
    if !ok_scheme {
        return;
    }
    let candidates: &[(&str, &[&str])] = if cfg!(target_os = "macos") {
        &[("open", &[url])]
    } else {
        &[("xdg-open", &[url]), ("sensible-browser", &[url])]
    };
    for (cmd, args) in candidates {
        if Command::new(cmd)
            .args(*args)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .is_ok()
        {
            return;
        }
    }
}

fn wait_for_callback(
    listener: &TcpListener,
    expected_state: &str,
    timeout: Duration,
) -> Result<String, String> {
    let deadline = Instant::now() + timeout;
    loop {
        match listener.accept() {
            Ok((mut stream, _)) => {
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                let mut buf = [0u8; 8192];
                let n = match stream.read(&mut buf) {
                    Ok(n) => n,
                    Err(_) => {
                        if Instant::now() >= deadline {
                            return Err("timed out waiting for OAuth callback (300s)".to_string());
                        }
                        continue;
                    }
                };
                if n == 0 {
                    if Instant::now() >= deadline {
                        return Err("timed out waiting for OAuth callback (300s)".to_string());
                    }
                    continue;
                }
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or("");
                let target = first_line.split_whitespace().nth(1).unwrap_or("");
                let query = target.split_once('?').map(|(_, q)| q).unwrap_or("");
                let mut code: Option<String> = None;
                let mut state: Option<String> = None;
                let mut error: Option<String> = None;
                for pair in query.split('&') {
                    let Some((k, v)) = pair.split_once('=') else {
                        continue;
                    };
                    let val = percent_decode(v);
                    match percent_decode(k).as_str() {
                        "code" => code = Some(val),
                        "state" => state = Some(val),
                        "error" => error = Some(val),
                        "error_description" => {
                            if let Some(ref mut e) = error {
                                e.push_str(": ");
                                e.push_str(&val);
                            }
                        }
                        _ => {}
                    }
                }
                if code.is_none() && state.is_none() && error.is_none() {
                    let _ = stream.write_all(
                        b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    );
                    let _ = stream.flush();
                    if Instant::now() >= deadline {
                        return Err("timed out waiting for OAuth callback (300s)".to_string());
                    }
                    continue;
                }
                let body = if error.is_some() {
                    "<html><body><h3>OAuth failed</h3>You can close this window.</body></html>"
                } else {
                    "<html><body><h3>OAuth complete</h3>You can close this window.</body></html>"
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
                if let Some(err) = error {
                    return Err(format!("OAuth authorization failed: {err}"));
                }
                if state.as_deref() != Some(expected_state) {
                    return Err("OAuth callback state mismatch".to_string());
                }
                return code.ok_or_else(|| "OAuth callback missing code".to_string());
            }
            Err(err)
                if err.kind() == std::io::ErrorKind::WouldBlock
                    || err.kind() == std::io::ErrorKind::TimedOut =>
            {
                if Instant::now() >= deadline {
                    return Err("timed out waiting for OAuth callback (300s)".to_string());
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(err) => return Err(format!("OAuth callback listener failed: {err}")),
        }
    }
}

pub fn login(
    server: &str,
    spec: &Map<String, Value>,
    opts: &LoginOptions,
) -> Result<Value, String> {
    let settings = settings(server, spec)?;
    let mut existing = load_cache(server);
    let client_secret = opts.client_secret.clone().or_else(|| {
        existing
            .get("client_secret")
            .and_then(Value::as_str)
            .map(ToString::to_string)
    });

    if let Some(refresh_token) = opts.refresh_token.clone() {
        let _guard = core::file_lock(&format!("oauth-{server}"));
        existing.insert("refresh_token".to_string(), json!(refresh_token));
        if let Some(ref secret) = client_secret {
            existing.insert("client_secret".to_string(), json!(secret));
        }
        save_cache(server, &existing)?;
        let token = refresh(server, &settings, &existing)?;
        return Ok(json!({
            "server": server,
            "mode": "refresh_token",
            "has_access_token": !token.is_empty(),
            "cache": cache_path(server),
        }));
    }

    if let Some(auth_url) = settings.authorization_url.clone() {
        let (verifier, challenge) = pkce_pair()?;
        let state = random_state()?;
        let (listener, redirect) = if let Some(uri) = settings.redirect_uri.clone() {
            let parsed = reqwest::Url::parse(&uri)
                .map_err(|e| format!("invalid oauth redirect_uri {uri:?}: {e}"))?;
            if parsed.scheme() != "http" || !parsed.host_str().is_some_and(is_loopback_host) {
                return Err(
                    "oauth redirect_uri must be an http:// loopback URL (127.0.0.1, localhost, or ::1)"
                        .to_string(),
                );
            }
            let port = parsed.port().ok_or_else(|| {
                "oauth redirect_uri must contain an explicit loopback port".to_string()
            })?;
            let listener = TcpListener::bind(("127.0.0.1", port))
                .map_err(|e| format!("cannot bind OAuth callback listener on port {port}: {e}"))?;
            (listener, uri)
        } else {
            let listener = TcpListener::bind(("127.0.0.1", 0))
                .map_err(|e| format!("cannot bind OAuth callback listener: {e}"))?;
            let port = listener.local_addr().map_err(|e| e.to_string())?.port();
            (listener, format!("http://127.0.0.1:{port}/callback"))
        };
        listener.set_nonblocking(true).map_err(|e| e.to_string())?;
        let mut url = format!(
            "{auth_url}{}response_type=code&client_id={}&redirect_uri={}&state={}&code_challenge={}&code_challenge_method=S256",
            if auth_url.contains('?') { "&" } else { "?" },
            url_encode(&settings.client_id),
            url_encode(&redirect),
            url_encode(&state),
            url_encode(&challenge),
        );
        if !settings.scopes.is_empty() {
            url.push_str(&format!("&scope={}", url_encode(&settings.scopes)));
        }
        println!("Open this URL to authorize {server}:");
        println!("{url}");
        let _ = std::io::stdout().flush();
        if !opts.no_browser {
            open_browser(&url);
        }
        let code = wait_for_callback(&listener, &state, Duration::from_secs(300))?;
        let mut params: Vec<(String, String)> = vec![
            ("grant_type".to_string(), "authorization_code".to_string()),
            ("code".to_string(), code),
            ("redirect_uri".to_string(), redirect.clone()),
            ("client_id".to_string(), settings.client_id.clone()),
            ("code_verifier".to_string(), verifier.clone()),
        ];
        if let Some(ref secret) = client_secret {
            if !secret.is_empty() {
                params.push(("client_secret".to_string(), secret.clone()));
            }
        }
        let token = post_token(&settings.token_url, &params)?;
        {
            let _guard = core::file_lock(&format!("oauth-{server}"));
            merge_token_cache(server, &settings, &token, client_secret.as_deref())?;
        }
        return Ok(json!({
            "server": server,
            "mode": "authorization_code+pkce",
            "token_type": token.get("token_type").cloned().unwrap_or(Value::Null),
            "has_refresh_token": token.get("refresh_token").is_some(),
            "cache": cache_path(server),
        }));
    }

    // 非交互：client_credentials grant
    let mut params: Vec<(String, String)> = vec![
        ("grant_type".to_string(), "client_credentials".to_string()),
        ("client_id".to_string(), settings.client_id.clone()),
    ];
    if let Some(ref secret) = client_secret {
        if !secret.is_empty() {
            params.push(("client_secret".to_string(), secret.clone()));
        }
    }
    if !settings.scopes.is_empty() {
        params.push(("scope".to_string(), settings.scopes.clone()));
    }
    let token = post_token(&settings.token_url, &params)?;
    {
        let _guard = core::file_lock(&format!("oauth-{server}"));
        merge_token_cache(server, &settings, &token, client_secret.as_deref())?;
    }
    Ok(json!({
        "server": server,
        "mode": "client_credentials",
        "token_type": token.get("token_type").cloned().unwrap_or(Value::Null),
        "has_refresh_token": token.get("refresh_token").is_some(),
        "expires_at": load_cache(server).get("expires_at").cloned().unwrap_or(Value::Null),
        "cache": cache_path(server),
    }))
}
