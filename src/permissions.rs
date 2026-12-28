//! ACP 权限策略与工具/命令 glob 白名单引擎。

use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

pub const READ_KINDS: [&str; 4] = ["read", "search", "think", "fetch"];
pub const WRITE_KINDS: [&str; 5] = ["edit", "delete", "move", "execute", "switch_mode"];
pub const PERMISSION_POLICIES: [&str; 4] = ["read", "write", "auto", "bypass"];
pub const ALLOW_PREFIXES: [&str; 3] = ["kind", "tool", "command"];

const READ_WORDS: [&str; 9] = [
    "read", "search", "list", "get", "view", "find", "fetch", "lookup", "grep",
];
const WRITE_WORDS: [&str; 13] = [
    "write", "edit", "delete", "remove", "move", "rename", "create", "update", "set", "patch",
    "execute", "run", "shell",
];

pub fn normalize_policy(value: Option<&str>) -> Result<String, String> {
    let raw = value.unwrap_or("read").trim();
    let policy = if raw.is_empty() {
        "read".to_string()
    } else {
        raw.to_lowercase()
    };
    if !PERMISSION_POLICIES.contains(&policy.as_str()) {
        return Err("permission policy must be read, write, auto or bypass".to_string());
    }
    Ok(policy)
}

pub fn normalize_allow_value(value: Option<&Value>) -> Result<Vec<String>, String> {
    let Some(v) = value else {
        return Ok(Vec::new());
    };
    match v {
        Value::Null => Ok(Vec::new()),
        Value::String(s) => normalize_allow_slice(std::slice::from_ref(s)),
        Value::Array(arr) => {
            let mut raw = Vec::with_capacity(arr.len());
            for item in arr {
                match item {
                    Value::String(s) => raw.push(s.clone()),
                    _ => return Err("permission allowlist entries must be strings".to_string()),
                }
            }
            normalize_allow_slice(&raw)
        }
        _ => Err("permission allowlist must be a list of strings".to_string()),
    }
}

pub fn normalize_allow_slice(items: &[String]) -> Result<Vec<String>, String> {
    let mut entries: Vec<String> = Vec::new();
    for raw in items {
        let mut entry = raw.trim().to_string();
        if entry.is_empty() {
            continue;
        }
        if let Some((prefix, pattern)) = entry.split_once(':') {
            let pref_norm = prefix.trim().to_lowercase();
            if ALLOW_PREFIXES.contains(&pref_norm.as_str()) {
                let pat = pattern.trim();
                if pat.is_empty() {
                    return Err(format!(
                        "permission allowlist entry {entry:?} has an empty pattern"
                    ));
                }
                entry = format!("{pref_norm}:{pat}");
            }
        }
        if !entries.contains(&entry) {
            entries.push(entry);
        }
    }
    Ok(entries)
}

pub fn validate_allow_for_policy(policy: &str, allow: &[String]) -> Result<(), String> {
    if !allow.is_empty() && (policy == "read" || policy == "bypass") {
        return Err("permission allowlist requires permission_policy auto or write".to_string());
    }
    Ok(())
}

/// 类 `fnmatchcase` 的大小写敏感 glob 匹配（支持 `*`、`?`、`[abc]`、`[!abc]`）。
pub fn fnmatchcase(text: &str, pattern: &str) -> bool {
    let t: Vec<char> = text.chars().collect();
    let p: Vec<char> = pattern.chars().collect();
    fn match_at(t: &[char], p: &[char]) -> bool {
        let mut ti = 0usize;
        let mut pi = 0usize;
        let mut star_pi: Option<usize> = None;
        let mut star_ti = 0usize;

        while ti < t.len() {
            if pi < p.len() && p[pi] == '?' {
                ti += 1;
                pi += 1;
            } else if pi < p.len() && p[pi] == '*' {
                star_pi = Some(pi);
                star_ti = ti;
                pi += 1;
            } else if pi < p.len() && p[pi] == '[' {
                if let Some((matched, next_pi)) = match_bracket(t[ti], &p[pi + 1..]) {
                    if matched {
                        ti += 1;
                        pi += 1 + next_pi;
                        continue;
                    }
                } else if p[pi] == t[ti] {
                    ti += 1;
                    pi += 1;
                    continue;
                }
                if let Some(sp) = star_pi {
                    pi = sp + 1;
                    star_ti += 1;
                    ti = star_ti;
                } else {
                    return false;
                }
            } else if pi < p.len() && p[pi] == t[ti] {
                ti += 1;
                pi += 1;
            } else if let Some(sp) = star_pi {
                pi = sp + 1;
                star_ti += 1;
                ti = star_ti;
            } else {
                return false;
            }
        }
        while pi < p.len() && p[pi] == '*' {
            pi += 1;
        }
        pi == p.len()
    }

    fn match_bracket(ch: char, rest: &[char]) -> Option<(bool, usize)> {
        if rest.is_empty() {
            return None;
        }
        let mut idx = 0usize;
        let mut negate = false;
        if rest[idx] == '!' || rest[idx] == '^' {
            negate = true;
            idx += 1;
        }
        let mut found_close = false;
        let mut hit = false;
        let start = idx;
        while idx < rest.len() {
            if rest[idx] == ']' && idx > start {
                found_close = true;
                idx += 1;
                break;
            }
            if idx + 2 < rest.len() && rest[idx + 1] == '-' && rest[idx + 2] != ']' {
                let lo = rest[idx];
                let hi = rest[idx + 2];
                if ch >= lo && ch <= hi {
                    hit = true;
                }
                idx += 3;
            } else {
                if rest[idx] == ch {
                    hit = true;
                }
                idx += 1;
            }
        }
        if !found_close {
            None
        } else {
            Some((if negate { !hit } else { hit }, idx))
        }
    }

    match_at(&t, &p)
}

const EXEC_TOOL_NAMES: &[&str] = &[
    "bash",
    "sh",
    "zsh",
    "shell",
    "terminal",
    "exec",
    "execute",
    "cmd",
    "powershell",
    "python",
    "python3",
    "node",
    "ruby",
    "perl",
];

fn is_exec_tool_name(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    EXEC_TOOL_NAMES.contains(&lower.as_str())
}

pub fn has_unsafe_shell_syntax(cmd: &str) -> bool {
    if cmd.is_empty() || cmd.contains(['\n', '\r', '\0']) {
        return true;
    }
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    for ch in cmd.chars() {
        if escaped {
            escaped = false;
            continue;
        }
        if in_single {
            if ch == '\'' {
                in_single = false;
            }
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if in_double {
            if ch == '"' {
                in_double = false;
            } else if ch == '`' || ch == '$' {
                return true;
            }
            continue;
        }
        match ch {
            '\'' => in_single = true,
            '"' => in_double = true,
            ';' | '&' | '|' | '`' | '$' | '<' | '>' | '(' | ')' => return true,
            _ => {}
        }
    }
    escaped || in_single || in_double
}

pub fn decide_permission(
    policy: &str,
    kind: &str,
    title: &str,
    allow: &[String],
    command: &str,
    tool: &str,
) -> Result<(bool, Option<String>), String> {
    let policy = normalize_policy(Some(policy))?;
    let kind_norm = kind.trim().to_lowercase();
    let title_text = title.trim();

    if policy == "bypass" {
        return Ok((true, Some("bypass".to_string())));
    }
    if READ_KINDS.contains(&kind_norm.as_str()) {
        return Ok((true, Some("read".to_string())));
    }

    static WORD_RE: OnceLock<Regex> = OnceLock::new();
    let word_re = WORD_RE.get_or_init(|| Regex::new(r"[A-Za-z0-9]+").unwrap());
    let title_lower = title_text.to_lowercase();
    let title_words: Vec<&str> = if kind_norm.is_empty() {
        word_re
            .find_iter(&title_lower)
            .map(|m| m.as_str())
            .collect()
    } else {
        Vec::new()
    };
    let title_has_write = title_words.iter().any(|w| WRITE_WORDS.contains(w));
    let tool_safe_for_title = tool.trim().is_empty()
        || (!is_exec_tool_name(tool) && crate::mcp::tool_is_read_only(tool, None));
    if !title_words.is_empty()
        && command.trim().is_empty()
        && tool_safe_for_title
        && READ_WORDS.contains(&title_words[0])
        && !title_has_write
    {
        return Ok((true, Some("read:title".to_string())));
    }

    if policy == "read" {
        return Ok((false, None));
    }

    if policy == "write" && allow.is_empty() && WRITE_KINDS.contains(&kind_norm.as_str()) {
        return Ok((true, Some("write".to_string())));
    }
    if policy == "write" && allow.is_empty() && title_has_write {
        return Ok((true, Some("write:title".to_string())));
    }

    if let Some(matched) = allowlist_match(allow, &kind_norm, title_text, tool, command) {
        return Ok((true, Some(format!("{policy}:{matched}"))));
    }
    Ok((false, None))
}

pub fn allowlist_match(
    entries: &[String],
    kind: &str,
    title: &str,
    tool: &str,
    command: &str,
) -> Option<String> {
    let kind_text = kind.trim().to_lowercase();
    let title_text = title.trim();
    let tool_text = tool.trim();
    // Provider 显式上报工具名时仅按工具名匹配，防止目标文件名（title）同名误批写工具。
    let tool_candidates: Vec<&str> = if !tool_text.is_empty() {
        vec![tool_text]
    } else {
        vec![title_text]
    };
    let command_text = command.trim();

    for raw in entries {
        let entry = raw.trim();
        if entry.is_empty() {
            continue;
        }
        if entry == "*" {
            return Some(entry.to_string());
        }
        if let Some((prefix, pattern)) = entry.split_once(':') {
            let pref = prefix.trim().to_lowercase();
            if ALLOW_PREFIXES.contains(&pref.as_str()) {
                let pat = pattern.trim();
                if pat.is_empty() {
                    continue;
                }
                if pref == "kind" {
                    if fnmatchcase(&kind_text, &pat.to_lowercase()) {
                        return Some(entry.to_string());
                    }
                } else if pref == "tool" {
                    let pat_low = pat.to_lowercase();
                    if tool_candidates
                        .iter()
                        .any(|c| !c.is_empty() && fnmatchcase(&c.to_lowercase(), &pat_low))
                    {
                        return Some(entry.to_string());
                    }
                } else if kind_text == "execute"
                    && !command_text.is_empty()
                    && !has_unsafe_shell_syntax(command_text)
                    && fnmatchcase(command_text, pat)
                {
                    return Some(entry.to_string());
                }
                continue;
            }
        }

        let entry_low = entry.to_lowercase();
        if fnmatchcase(&kind_text, &entry_low) {
            return Some(entry.to_string());
        }
        if tool_candidates
            .iter()
            .any(|c| !c.is_empty() && fnmatchcase(&c.to_lowercase(), &entry_low))
        {
            return Some(entry.to_string());
        }
    }
    None
}

/// 从 ACP `toolCall` 提取 `(kind, title, tool_name, command)`。
pub fn extract_tool_facts(tool: &Value) -> (String, String, String, String) {
    let Some(obj) = tool.as_object() else {
        return (String::new(), String::new(), String::new(), String::new());
    };
    let kind = obj
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_lowercase();
    let title = obj
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let mut tool_name = String::new();
    for key in ["name", "toolName", "tool_name"] {
        if let Some(s) = obj.get(key).and_then(Value::as_str) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                tool_name = trimmed.to_string();
                break;
            }
        }
    }
    let command = extract_command(obj);
    (kind, title, tool_name, command)
}

fn value_is_nonempty(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::String(s) => !s.trim().is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(m) => !m.is_empty(),
        _ => true,
    }
}

fn extract_command(obj: &serde_json::Map<String, Value>) -> String {
    let mut saw_nonempty_raw_input = false;
    if let Some(v) = obj.get("rawInput") {
        if value_is_nonempty(v) {
            saw_nonempty_raw_input = true;
            let c = command_value(v);
            if !c.is_empty() {
                return c;
            }
        }
    }
    for key in ["command", "cmd", "shellCommand", "input"] {
        if let Some(v) = obj.get(key) {
            let c = command_value(v);
            if !c.is_empty() {
                return c;
            }
        }
    }
    if saw_nonempty_raw_input {
        return String::new();
    }
    if let Some(title) = obj.get("title").and_then(Value::as_str) {
        static CMD_RE: OnceLock<Regex> = OnceLock::new();
        let re = CMD_RE.get_or_init(|| {
            Regex::new(r"(?i)(?:run|command|shell|exec(?:ute)?)\s*[:：]\s*(.+)$").unwrap()
        });
        if let Some(caps) = re.captures(title) {
            let trimmed = caps[1].trim().trim_matches(['`', '"', '\'']);
            return trimmed.to_string();
        }
    }
    String::new()
}

fn command_value(val: &Value) -> String {
    match val {
        Value::String(s) => {
            let text = s.trim();
            if text.is_empty() {
                return String::new();
            }
            if text.starts_with('{') {
                if let Ok(parsed) = serde_json::from_str::<Value>(text) {
                    let inner = command_value(&parsed);
                    if !inner.is_empty() {
                        return inner;
                    }
                }
            }
            text.to_string()
        }
        Value::Object(map) => {
            for key in ["command", "cmd", "shellCommand", "value"] {
                if let Some(v) = map.get(key) {
                    let found = command_value(v);
                    if !found.is_empty() {
                        if let Some(Value::Array(args)) =
                            map.get("args").or_else(|| map.get("arguments"))
                        {
                            let rest = join_array(args);
                            if !rest.trim().is_empty() {
                                return format!("{found} {rest}");
                            }
                        }
                        return found;
                    }
                }
            }
            if let Some(Value::Array(argv)) = map.get("argv") {
                return join_array(argv);
            }
            String::new()
        }
        Value::Array(arr) => join_array(arr),
        _ => String::new(),
    }
}

fn join_array(arr: &[Value]) -> String {
    arr.iter()
        .map(|v| match v {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        })
        .collect::<Vec<_>>()
        .join(" ")
}
