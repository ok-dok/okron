//! GATE/1 本地门控判定引擎：水位线、跳过预算、失败策略、指数退避断路器与三种宿主输出协议。

use crate::core;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const PROTOCOLS: [&str; 3] = ["hermes", "exit", "json"];
const MAX_CONTEXT_CHARS: usize = 8192;

pub fn resolve_gate(name: &str) -> Result<PathBuf, String> {
    if name.contains('/') || name.starts_with('.') || name.is_empty() {
        return Err(format!("okron: illegal gate name {name:?}"));
    }
    let dirs = core::gate_dirs();
    for root in &dirs {
        let base = core::expand_tilde(root);
        for cand in [
            base.join(name),
            base.join(format!("{name}.py")),
            base.join(format!("{name}.sh")),
        ] {
            if cand.is_file() {
                return Ok(cand);
            }
        }
    }
    let joined = dirs
        .iter()
        .map(|p| p.display().to_string())
        .collect::<Vec<_>>()
        .join(", ");
    Err(format!("okron: no gate {name:?} in {joined}"))
}

pub fn gate_state_path(name: &str) -> PathBuf {
    core::home()
        .join("internal")
        .join("gates")
        .join(format!("{name}.json"))
}

pub fn load_gate_state(name: &str) -> Map<String, Value> {
    let path = gate_state_path(name);
    if let Some(Value::Object(map)) = core::read_json(&path) {
        return map;
    }
    let legacy = core::home().join("state").join(format!("{name}.json"));
    match core::read_json(&legacy) {
        Some(Value::Object(map)) => map,
        _ => Map::new(),
    }
}

pub fn save_gate_state(name: &str, st: &Map<String, Value>) {
    let _ = core::write_json(&gate_state_path(name), st);
}

pub struct ScriptOutput {
    pub ok: bool,
    pub stdout: String,
    pub stderr: String,
    pub ms: u64,
    pub returncode: i32,
}

pub fn run_gate_script(
    name: &str,
    gate: &Path,
    st: &Map<String, Value>,
    env_extra: Option<&HashMap<String, String>>,
) -> ScriptOutput {
    let timeout_s = core::env_float("OKRON_TIMEOUT", 20.0).max(0.1);
    let max_output = core::env_int("OKRON_MAX_OUTPUT", 8192).max(256) as usize;
    let overlap = core::env_int("OKRON_OVERLAP", 300) as f64;

    let last_admit = st
        .get("last_admit_at")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let effective_admit = (last_admit - overlap).max(0.0);

    let mut cmd = match crate::sandbox::gate_command(gate) {
        Ok(cmd) => cmd,
        Err(err) => {
            return ScriptOutput {
                ok: false,
                stdout: String::new(),
                stderr: format!("sandbox error: {err}"),
                ms: 0,
                returncode: -1,
            };
        }
    };
    if let Some(parent) = gate.parent() {
        if !parent.as_os_str().is_empty() {
            cmd.current_dir(parent);
        }
    }
    let cursor_str = st
        .get("cursor")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    cmd.env("GATE_NAME", name)
        .env("GATE_STATE", core::home().join("state"))
        .env("GATE_CURSOR", &cursor_str)
        .env("OKRON_CURSOR", &cursor_str)
        .env("GATE_NOW", (core::now_epoch_f64() as i64).to_string())
        .env("GATE_LAST_ADMIT", core::iso(Some(effective_admit)))
        .env("GATE_LAST_ADMIT_TS", (effective_admit as i64).to_string());
    if let Some(extra) = env_extra {
        for (k, v) in extra {
            cmd.env(k, v);
        }
    }

    let out = match crate::process::run_command(
        cmd,
        None,
        Duration::from_secs_f64(timeout_s),
        crate::process::DEFAULT_MAX_CAPTURE_BYTES,
        true,
        None,
    ) {
        Ok(o) => o,
        Err(exc) => {
            return ScriptOutput {
                ok: false,
                stdout: String::new(),
                stderr: format!("spawn failed: {exc}"),
                ms: 0,
                returncode: -1,
            };
        }
    };

    let err_msg = if out.timed_out {
        format!("timeout after {timeout_s:.0}s")
    } else {
        let trimmed = out.stderr.trim();
        if !trimmed.is_empty() {
            trimmed.to_string()
        } else if out.ok {
            String::new()
        } else {
            format!("exit {}", out.returncode)
        }
    };
    let (out_tail, _) = core::truncate_tail_chars(&out.stdout, max_output);
    let (err_tail, _) = core::truncate_tail_chars(&err_msg, 800);

    ScriptOutput {
        ok: out.ok,
        stdout: out_tail,
        stderr: err_tail,
        ms: out.ms,
        returncode: out.returncode,
    }
}

pub fn parse_verdict(stdout: &str) -> Option<Map<String, Value>> {
    let last_line = stdout
        .lines()
        .rev()
        .find(|ln| !ln.trim().is_empty())?
        .trim();
    let raw: Value = serde_json::from_str(last_line).ok()?;
    let mut map = raw.as_object()?.clone();
    let decision = map.get("decision").and_then(Value::as_str)?.to_lowercase();
    if decision != "run" && decision != "skip" {
        return None;
    }
    map.insert("decision".to_string(), Value::String(decision));
    Some(map)
}

pub fn verdict_problem(verdict: &Map<String, Value>) -> Option<String> {
    if let Some(nb) = verdict.get("not_before") {
        if !nb.is_null() && !nb.is_number() {
            return Some(format!(
                "not_before must be epoch seconds (number), got {}",
                core::json_type_name(nb)
            ));
        }
    }
    if let Some(budget) = verdict.get("max_consecutive_skips") {
        if !budget.is_null() {
            match budget.as_i64() {
                Some(n) if n >= 0 && !budget.is_boolean() => {}
                _ => {
                    return Some(format!(
                        "max_consecutive_skips must be a non-negative integer, got {budget}"
                    ))
                }
            }
        }
    }
    None
}

pub fn format_context(ctx: Option<&Value>) -> String {
    let Some(val) = ctx else {
        return String::new();
    };
    match val {
        Value::Null => String::new(),
        Value::String(s) => s.trim_end().to_string(),
        Value::Array(arr) if arr.is_empty() => String::new(),
        Value::Object(map) if map.is_empty() => String::new(),
        Value::Object(map) => map
            .iter()
            .map(|(k, v)| match v {
                Value::String(s) => format!("- {k}: {s}"),
                other => format!(
                    "- {k}: {}",
                    serde_json::to_string(other).unwrap_or_default()
                ),
            })
            .collect::<Vec<_>>()
            .join("\n"),
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

pub fn clip_context(ctx: &Value) -> Value {
    if ctx.is_null() {
        return Value::Null;
    }
    let text = match ctx {
        Value::String(s) => s.clone(),
        other => serde_json::to_string(other).unwrap_or_default(),
    };
    if text.chars().count() <= MAX_CONTEXT_CHARS {
        return ctx.clone();
    }
    let head = core::truncate_head_chars(&text, MAX_CONTEXT_CHARS);
    Value::String(format!("{head}…(truncated)"))
}

pub fn error_code(err: &str) -> &'static str {
    let lower = err.to_lowercase();
    if lower.starts_with("timeout") {
        "timeout"
    } else if lower.contains("invalid verdict") || lower.contains("unparseable") {
        "parse_error"
    } else {
        "crashed"
    }
}

pub fn decide(
    name: &str,
    gate: &Path,
    st: &Map<String, Value>,
    env_extra: Option<&HashMap<String, String>>,
) -> Map<String, Value> {
    let now = core::now_epoch_f64();
    let nb = st.get("not_before").and_then(Value::as_f64).unwrap_or(0.0);
    if nb > now {
        let mut m = Map::new();
        m.insert("decision".to_string(), json!("skip"));
        m.insert(
            "reason".to_string(),
            json!(format!("backoff until {}", core::iso(Some(nb)))),
        );
        m.insert("context".to_string(), Value::Null);
        m.insert("ms".to_string(), json!(0));
        m.insert("error".to_string(), json!(""));
        m.insert("source".to_string(), json!("backoff"));
        return m;
    }

    let mut run = run_gate_script(name, gate, st, env_extra);
    let mut verdict = if run.ok {
        parse_verdict(&run.stdout)
    } else {
        None
    };
    if let Some(ref v) = verdict {
        if let Some(problem) = verdict_problem(v) {
            verdict = None;
            run.stderr = format!("invalid verdict: {problem}");
        }
    }

    let Some(mut v) = verdict else {
        let detail = if run.stderr.is_empty() {
            "unparseable verdict".to_string()
        } else {
            run.stderr
        };
        let prev_errors = st
            .get("consecutive_errors")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let errors = prev_errors + 1;
        let limit = core::env_int("OKRON_MAX_ERRORS", 3).max(1);
        let code = error_code(&detail);
        if errors >= limit {
            let base = core::env_float("OKRON_ERROR_BACKOFF", 300.0).max(1.0);
            let exp = (errors - limit).min(4) as u32;
            let backoff = base * (2f64.powi(exp as i32));
            let until = now + backoff;
            let mut m = Map::new();
            m.insert("decision".to_string(), json!("skip"));
            m.insert(
                "reason".to_string(),
                json!(format!(
                    "circuit open: {errors} consecutive errors, retry after {}",
                    core::iso(Some(until))
                )),
            );
            m.insert("context".to_string(), Value::Null);
            m.insert("ms".to_string(), json!(run.ms));
            m.insert("error".to_string(), json!(detail));
            m.insert("source".to_string(), json!("circuit"));
            m.insert("errors".to_string(), json!(errors));
            m.insert(
                "opened".to_string(),
                json!(prev_errors < limit && errors >= limit),
            );
            m.insert("code".to_string(), json!(code));
            m.insert("exit".to_string(), json!(run.returncode));
            m.insert("not_before".to_string(), json!(until));
            return m;
        }
        let open_policy = core::on_error_policy() != "closed";
        let mut m = Map::new();
        m.insert(
            "decision".to_string(),
            json!(if open_policy { "run" } else { "skip" }),
        );
        m.insert(
            "reason".to_string(),
            json!(if open_policy {
                "gate error → wake (fail-open)"
            } else {
                "gate error → skip (fail-closed)"
            }),
        );
        m.insert("context".to_string(), Value::Null);
        m.insert("ms".to_string(), json!(run.ms));
        m.insert("error".to_string(), json!(detail));
        m.insert("source".to_string(), json!("error"));
        m.insert("errors".to_string(), json!(errors));
        m.insert("code".to_string(), json!(code));
        m.insert("exit".to_string(), json!(run.returncode));
        return m;
    };

    v.insert("ms".to_string(), json!(run.ms));
    v.insert("error".to_string(), json!(""));
    v.insert("source".to_string(), json!("gate"));
    if let Some(ctx) = v.get("context").cloned() {
        if !ctx.is_null() {
            v.insert("context".to_string(), clip_context(&ctx));
        }
    }

    let default_budget = core::env_int("OKRON_MAX_SKIPS", 6);
    let budget = v
        .get("max_consecutive_skips")
        .and_then(Value::as_i64)
        .filter(|&b| b > 0)
        .unwrap_or(default_budget);
    let consecutive_skips = st
        .get("consecutive_skips")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    if v.get("decision").and_then(Value::as_str) == Some("skip") && consecutive_skips >= budget {
        v.insert("decision".to_string(), json!("run"));
        v.insert(
            "reason".to_string(),
            json!(format!("skip budget exhausted ({budget})")),
        );
        v.insert("source".to_string(), json!("budget"));
    }
    v
}

pub fn apply_gate_state(
    mut st: Map<String, Value>,
    verdict: &Map<String, Value>,
) -> Map<String, Value> {
    let now = core::now_epoch_f64();
    let decision = verdict
        .get("decision")
        .and_then(Value::as_str)
        .unwrap_or("skip");
    let reason = verdict.get("reason").and_then(Value::as_str).unwrap_or("");
    let ms = verdict.get("ms").and_then(Value::as_u64).unwrap_or(0);

    st.insert("last_decision".to_string(), json!(decision));
    st.insert("last_reason".to_string(), json!(reason));
    st.insert("last_evaluated_at".to_string(), json!(now));
    st.insert("last_duration_ms".to_string(), json!(ms));

    match verdict.get("source").and_then(Value::as_str) {
        Some("error") => {
            let errs = st
                .get("consecutive_errors")
                .and_then(Value::as_i64)
                .unwrap_or(0)
                + 1;
            let err_text = verdict.get("error").and_then(Value::as_str).unwrap_or("");
            st.insert("consecutive_errors".to_string(), json!(errs));
            st.insert(
                "last_error".to_string(),
                json!(core::truncate_head_chars(err_text, 400)),
            );
        }
        Some("circuit") => {
            let errs = verdict
                .get("errors")
                .and_then(Value::as_i64)
                .or_else(|| st.get("consecutive_errors").and_then(Value::as_i64))
                .unwrap_or(0);
            st.insert("consecutive_errors".to_string(), json!(errs));
        }
        Some("gate" | "budget") => {
            st.insert("consecutive_errors".to_string(), json!(0));
            st.remove("last_error");
        }
        _ => {}
    }

    if decision == "run" {
        let total_runs = st.get("total_runs").and_then(Value::as_i64).unwrap_or(0) + 1;
        st.insert("consecutive_skips".to_string(), json!(0));
        st.insert("last_admit_at".to_string(), json!(now));
        st.insert("total_runs".to_string(), json!(total_runs));
        st.remove("not_before");
    } else {
        let skips = st
            .get("consecutive_skips")
            .and_then(Value::as_i64)
            .unwrap_or(0)
            + 1;
        let total_skips = st.get("total_skips").and_then(Value::as_i64).unwrap_or(0) + 1;
        st.insert("consecutive_skips".to_string(), json!(skips));
        st.insert("total_skips".to_string(), json!(total_skips));
        if let Some(nb) = verdict.get("not_before").and_then(Value::as_f64) {
            if nb > 0.0 {
                st.insert("not_before".to_string(), json!(nb));
            }
        }
    }
    st
}

pub fn evaluate_gate(
    name: &str,
    env_extra: Option<&HashMap<String, String>>,
) -> Result<Map<String, Value>, String> {
    let _ = core::ensure_dirs();
    let _guard = core::file_lock(&format!("gate-{name}"));
    let gate_path = resolve_gate(name)?;
    let st = load_gate_state(name);
    let mut verdict = decide(name, &gate_path, &st, env_extra);
    let updated = apply_gate_state(st, &verdict);
    save_gate_state(name, &updated);

    let err_short = core::truncate_head_chars(
        verdict.get("error").and_then(Value::as_str).unwrap_or(""),
        200,
    );
    core::append_log(json!({
        "kind": "gate",
        "gate": name,
        "decision": verdict.get("decision").and_then(Value::as_str).unwrap_or("skip"),
        "reason": verdict.get("reason").and_then(Value::as_str).unwrap_or(""),
        "source": verdict.get("source").and_then(Value::as_str).unwrap_or(""),
        "code": verdict.get("code").and_then(Value::as_str).unwrap_or(""),
        "ms": verdict.get("ms").and_then(Value::as_u64).unwrap_or(0),
        "error": err_short,
    }));

    if verdict.get("source").and_then(Value::as_str) == Some("circuit")
        && verdict.get("opened").and_then(Value::as_bool) == Some(true)
    {
        let last_err = core::truncate_head_chars(
            updated
                .get("last_error")
                .and_then(Value::as_str)
                .unwrap_or(""),
            200,
        );
        core::emit_alert(
            "circuit_open",
            json!({
                "gate": name,
                "message": verdict.get("reason").and_then(Value::as_str).unwrap_or(""),
                "errors": updated.get("consecutive_errors").and_then(Value::as_i64).unwrap_or(0),
                "retry_at": core::iso(verdict.get("not_before").and_then(Value::as_f64)),
                "last_error": last_err,
            }),
        );
    }

    verdict.insert("gate".to_string(), json!(name));
    Ok(verdict)
}

pub fn template_names() -> &'static [&'static str] {
    &[
        "basic",
        "git-changes",
        "github-pr-files",
        "http-json",
        "rss-atom",
    ]
}

fn template_body(template: &str, gate_name: &str) -> Option<String> {
    let body = match template {
        "basic" => {
            r#"#!/usr/bin/env python3
"""GATE/1 模板：运行 CHECK_CMD，仅当其输出与上次不同时返回 run。

配置示例：
  export CHECK_CMD='curl -fsS https://example.com/status'
  export CHECK_REASON='状态接口发生变化'
"""
import hashlib
import json
import os
import subprocess
from pathlib import Path


def emit(**kw):
    print(json.dumps({"v": 1, **kw}))


cmd = os.environ.get("CHECK_CMD", "").strip()
if not cmd:
    emit(decision="skip", reason="CHECK_CMD is not set")
    raise SystemExit(0)

result = subprocess.run(cmd, shell=True, capture_output=True, text=True, timeout=15)
if result.returncode != 0:
    emit(decision="run", reason=f"CHECK_CMD failed (exit {result.returncode})",
         context={"stderr": result.stderr[-2000:]})
    raise SystemExit(0)

output = result.stdout
digest = hashlib.sha256(output.encode()).hexdigest()
state_dir = Path(os.environ.get("GATE_STATE", "/tmp")) / "gate-templates"
state_dir.mkdir(parents=True, exist_ok=True)
state_file = state_dir / f"{os.environ.get('GATE_NAME', 'gate')}.basic.json"
previous = state_file.read_text() if state_file.is_file() else ""
if previous == digest:
    emit(decision="skip", reason="command output unchanged")
else:
    if os.environ.get("GATE_DRY_RUN") != "1":
        state_file.write_text(digest)
    emit(decision="run", reason=os.environ.get("CHECK_REASON", "command output changed"),
         context={"output": output[:4000]})
"#
        }
        "git-changes" => {
            r#"#!/usr/bin/env python3
"""GATE/1 模板：检查 REPO_DIR 在上次准入之后是否有新提交。"""
import json
import os
import subprocess
from pathlib import Path


def emit(**kw):
    print(json.dumps({"v": 1, **kw}))


repo = Path(os.environ.get("REPO_DIR", ".")).expanduser()
if not repo.is_dir():
    emit(decision="skip", reason=f"REPO_DIR not found: {repo}")
    raise SystemExit(0)

try:
    since = int(float(os.environ.get("GATE_LAST_ADMIT_TS") or 0))
    if since <= 0:
        head = subprocess.check_output(
            ["git", "-C", str(repo), "log", "-1", "--format=%H %s"],
            text=True, stderr=subprocess.DEVNULL).strip()
        if not head:
            emit(decision="skip", reason="no commits yet")
        else:
            emit(decision="run", reason="initial git snapshot", context={"head": head})
        raise SystemExit(0)
    out = subprocess.check_output(
        ["git", "-C", str(repo), "log", f"--since=@{since}", "--format=%H %s"],
        text=True, stderr=subprocess.DEVNULL).strip()
except Exception as exc:
    emit(decision="run", reason=f"git check failed: {exc}")
    raise SystemExit(0)

if out:
    commits = out.splitlines()[:20]
    emit(decision="run", reason=f"{len(commits)} new commit(s)",
         context={"commits": commits})
else:
    emit(decision="skip", reason="no new commits since last admit")
"#
        }
        "github-pr-files" => {
            r#"#!/usr/bin/env python3
"""GATE/1 模板：读取 OKRON_EVENT_FILE 中的 GitHub PR 事件，拉取变更文件并按路径过滤。

环境变量：
  OKRON_EVENT_FILE   Webhook 分发器注入的事件 JSON 数组路径
  GITHUB_TOKEN_ENV   存放 token 的环境变量名（默认 GITHUB_TOKEN）
  GITHUB_API_BASE    API 根地址（默认 https://api.github.com）
  FILTER_PATHS       逗号分隔的包含 glob（如 src/*.rs,Cargo.toml）
  EXCLUDE_PATHS      逗号分隔的排除 glob（如 docs/*,*.md）
"""
import fnmatch
import json
import os
import re
import sys
import urllib.parse
import urllib.request
from pathlib import Path

SAFE_SEGMENT = re.compile(r"^[A-Za-z0-9_.-]+$")


def emit(**kw):
    print(json.dumps({"v": 1, **kw}, ensure_ascii=False))


def split_globs(raw):
    return [part.strip() for part in raw.split(",") if part.strip()]


def extract_pr(event):
    payload = event.get("payload") if isinstance(event, dict) and isinstance(event.get("payload"), dict) else event
    if not isinstance(payload, dict):
        return None
    repo_obj = payload.get("repository") or {}
    full_name = str(repo_obj.get("full_name") or "").strip()
    if "/" not in full_name:
        owner_obj = repo_obj.get("owner") or {}
        owner = str(owner_obj.get("login") or owner_obj.get("name") or "").strip()
        name = str(repo_obj.get("name") or "").strip()
    else:
        parts = full_name.split("/")
        if len(parts) != 2:
            return None
        owner, name = parts[0].strip(), parts[1].strip()
    pr_obj = payload.get("pull_request") or {}
    number = pr_obj.get("number") or payload.get("number")
    if not owner or not name or not SAFE_SEGMENT.match(owner) or not SAFE_SEGMENT.match(name):
        return None
    if owner in (".", "..") or name in (".", ".."):
        return None
    if not isinstance(number, int) or isinstance(number, bool) or number <= 0:
        return None
    return owner, name, number


def fetch_pr_files(api_base, token, owner, repo, number):
    files = []
    base = api_base.rstrip("/")
    for page in range(1, 11):
        url = (
            f"{base}/repos/{urllib.parse.quote(owner, safe='')}/"
            f"{urllib.parse.quote(repo, safe='')}/pulls/{number}/files"
            f"?per_page=100&page={page}"
        )
        req = urllib.request.Request(
            url,
            headers={
                "Authorization": f"Bearer {token}",
                "Accept": "application/vnd.github+json",
                "User-Agent": "okron-gate/1.1",
            },
        )
        with urllib.request.urlopen(req, timeout=15) as resp:
            raw = resp.read(2 * 1024 * 1024)
        batch = json.loads(raw)
        if not isinstance(batch, list):
            raise RuntimeError("unexpected GitHub files API response")
        for item in batch:
            if not isinstance(item, dict):
                continue
            for key in ("filename", "previous_filename"):
                val = item.get(key)
                if isinstance(val, str) and val.strip():
                    files.append(val.strip())
        if len(batch) < 100:
            return sorted(set(files))
        if page == 10:
            raise RuntimeError("GitHub PR changed files exceeded 1000-file pagination limit")
    return sorted(set(files))


event_file = os.environ.get("OKRON_EVENT_FILE", "").strip()
if not event_file:
    emit(decision="skip", reason="OKRON_EVENT_FILE is not set")
    raise SystemExit(0)

raw_events = json.loads(Path(event_file).read_text(encoding="utf-8"))
events = raw_events if isinstance(raw_events, list) else [raw_events]
targets = []
for ev in events:
    info = extract_pr(ev)
    if info and info not in targets:
        targets.append(info)

if not targets:
    emit(decision="skip", reason="no pull_request target in event batch")
    raise SystemExit(0)

token_env = os.environ.get("GITHUB_TOKEN_ENV", "GITHUB_TOKEN").strip() or "GITHUB_TOKEN"
token = os.environ.get(token_env, "").strip()
if not token:
    print(f"missing GitHub token env {token_env}", file=sys.stderr)
    raise SystemExit(1)

api_base = os.environ.get("GITHUB_API_BASE", "https://api.github.com").strip() or "https://api.github.com"
include_globs = split_globs(os.environ.get("FILTER_PATHS", ""))
exclude_globs = split_globs(os.environ.get("EXCLUDE_PATHS", ""))

all_files = []
matched = []
for owner, repo, number in targets:
    pr_files = fetch_pr_files(api_base, token, owner, repo, number)
    all_files.extend(pr_files)
    for path in pr_files:
        if include_globs and not any(fnmatch.fnmatchcase(path, pat) for pat in include_globs):
            continue
        if exclude_globs and any(fnmatch.fnmatchcase(path, pat) for pat in exclude_globs):
            continue
        if path not in matched:
            matched.append(path)

if not matched:
    emit(decision="skip", reason="no changed PR files matched path filter")
else:
    first_owner, first_repo, first_num = targets[0]
    emit(
        decision="run",
        reason=f"{len(matched)} PR file(s) matched",
        context={
            "pr": f"{first_owner}/{first_repo}#{first_num}",
            "matched_files": matched[:50],
            "total_changed_files": len(set(all_files)),
        },
    )
"#
        }
        "http-json" => {
            r#"#!/usr/bin/env python3
"""GATE/1 模板：请求 CHECK_URL（JSON），响应内容变化时返回 run。"""
import hashlib
import json
import os
import urllib.request
from pathlib import Path


def emit(**kw):
    print(json.dumps({"v": 1, **kw}))


url = os.environ.get("CHECK_URL", "").strip()
if not url:
    emit(decision="skip", reason="CHECK_URL is not set")
    raise SystemExit(0)

try:
    req = urllib.request.Request(url, headers={"User-Agent": "okron-gate/1.0"})
    with urllib.request.urlopen(req, timeout=15) as resp:
        raw = resp.read(2 * 1024 * 1024)
except Exception as exc:
    emit(decision="run", reason=f"request failed: {exc}")
    raise SystemExit(0)

try:
    parsed = json.loads(raw)
    canonical = json.dumps(parsed, sort_keys=True, ensure_ascii=False)
except Exception:
    canonical = raw.decode("utf-8", errors="replace")

digest = hashlib.sha256(canonical.encode()).hexdigest()
state_dir = Path(os.environ.get("GATE_STATE", "/tmp")) / "gate-templates"
state_dir.mkdir(parents=True, exist_ok=True)
state_file = state_dir / f"{os.environ.get('GATE_NAME', 'gate')}.http-json.txt"
previous = state_file.read_text() if state_file.is_file() else ""
if previous == digest:
    emit(decision="skip", reason="response unchanged")
else:
    if os.environ.get("GATE_DRY_RUN") != "1":
        state_file.write_text(digest)
    emit(decision="run", reason="HTTP JSON response changed",
         context={"url": url, "body": canonical[:4000]})
"#
        }
        "rss-atom" => {
            r#"#!/usr/bin/env python3
"""GATE/1 模板：请求 FEED_URL（HTTP/HTTPS 或本地文件），RSS/Atom 条目变化时返回 run。"""
import hashlib
import json
import os
import urllib.request
import xml.etree.ElementTree as ET
from pathlib import Path


def emit(**kw):
    print(json.dumps({"v": 1, **kw}))


feed = os.environ.get("FEED_URL", "").strip()
if not feed:
    emit(decision="skip", reason="FEED_URL is not set")
    raise SystemExit(0)

try:
    if feed.startswith(("http://", "https://")):
        req = urllib.request.Request(feed, headers={"User-Agent": "okron-gate/1.0"})
        with urllib.request.urlopen(req, timeout=15) as resp:
            raw = resp.read(2 * 1024 * 1024)
    else:
        path = feed[7:] if feed.startswith("file://") else feed
        raw = Path(path).expanduser().read_bytes()
except Exception as exc:
    emit(decision="run", reason=f"feed fetch failed: {exc}")
    raise SystemExit(0)

try:
    root = ET.fromstring(raw)
except Exception as exc:
    emit(decision="run", reason=f"feed parse failed: {exc}")
    raise SystemExit(0)


def child_text(node, name):
    for child in list(node):
        if child.tag.rsplit("}", 1)[-1] == name:
            return (child.text or child.attrib.get("href") or "").strip()
    return ""


entries = []
for node in root.iter():
    if node.tag.rsplit("}", 1)[-1] in ("item", "entry"):
        entries.append({
            "title": child_text(node, "title"),
            "link": child_text(node, "link") or child_text(node, "id"),
            "updated": child_text(node, "updated") or child_text(node, "pubDate"),
        })
if not entries:
    emit(decision="skip", reason="feed has no entries")
    raise SystemExit(0)

canonical = json.dumps(entries, sort_keys=True, ensure_ascii=False)
digest = hashlib.sha256(canonical.encode()).hexdigest()
state_dir = Path(os.environ.get("GATE_STATE", "/tmp")) / "gate-templates"
state_dir.mkdir(parents=True, exist_ok=True)
state_file = state_dir / f"{os.environ.get('GATE_NAME', 'gate')}.rss-atom.txt"
previous = state_file.read_text() if state_file.is_file() else ""
if previous == digest:
    emit(decision="skip", reason="feed entries unchanged")
else:
    if os.environ.get("GATE_DRY_RUN") != "1":
        state_file.write_text(digest)
    emit(decision="run", reason=f"{len(entries)} feed entries changed",
         context={"feed": feed, "entries": entries[:10]})
"#
        }
        _ => return None,
    };
    Some(body.replacen(
        "#!/usr/bin/env python3\n",
        &format!("#!/usr/bin/env python3\n# gate: {gate_name}\n"),
        1,
    ))
}

pub fn write_template(template: &str, gate_name: &str, force: bool) -> Result<PathBuf, String> {
    let Some(body) = template_body(template, gate_name) else {
        return Err(format!(
            "unknown gate template {template:?} (available: {})",
            template_names().join(", ")
        ));
    };
    if !crate::agents::name_re().is_match(gate_name) {
        return Err(format!(
            "okron: bad gate name {gate_name:?} (use lowercase letters, digits, - or _)"
        ));
    }
    let _ = core::ensure_dirs();
    let dir = core::home().join("gates");
    let path = dir.join(format!("{gate_name}.py"));
    if path.exists() && !force {
        return Err(format!(
            "gate already exists: {} (use --force to overwrite)",
            path.display()
        ));
    }
    core::write_text_atomic(&path, &body, 0o755)
        .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    Ok(path)
}

pub fn emit(verdict: &Map<String, Value>, protocol: &str) -> i32 {
    let proto = if PROTOCOLS.contains(&protocol) {
        protocol
    } else {
        "hermes"
    };
    let run = verdict.get("decision").and_then(Value::as_str) == Some("run");
    if proto == "json" {
        println!(
            "{}",
            serde_json::to_string(verdict).unwrap_or_else(|_| "{}".to_string())
        );
        return 0;
    }
    let body = if run {
        format_context(verdict.get("context"))
    } else {
        String::new()
    };
    if !body.is_empty() {
        println!("{body}");
    }
    if proto == "hermes" {
        println!("{}", json!({"wakeAgent": run}));
        return 0;
    }
    if run {
        0
    } else {
        core::env_int("OKRON_SKIP_EXIT", 10) as i32
    }
}
