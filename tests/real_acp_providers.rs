use okron::acp::AcpRunner;
use regex::Regex;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::env;
use std::fs;
use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;
use tempfile::TempDir;

static E2E_SERIAL: Mutex<()> = Mutex::new(());

fn okron_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_okron"))
}

fn fake_mcp_script() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("fake_mcp.py")
}

fn find_executable(name: &str, fallback_rel_home: &str) -> Option<PathBuf> {
    if let Some(paths) = env::var_os("PATH") {
        for dir in env::split_paths(&paths) {
            let cand = dir.join(name);
            if is_exec(&cand) {
                return Some(cand);
            }
        }
    }
    let home = okron::core::user_home_dir();
    let fb = home.join(fallback_rel_home);
    if is_exec(&fb) {
        Some(fb)
    } else {
        None
    }
}

fn is_exec(path: &Path) -> bool {
    fs::metadata(path)
        .map(|m| m.is_file() && (m.permissions().mode() & 0o111) != 0)
        .unwrap_or(false)
}

/// Read a full HTTP/1.1 request (headers + Content-Length body) from a stream.
fn read_http_request(stream: &mut TcpStream) -> Option<(String, String, Vec<u8>)> {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let mut buf = Vec::with_capacity(4096);
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
        match stream.read(&mut chunk) {
            Ok(0) => return None,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(_) => return None,
        }
    };

    let mut hdrs = [httparse::EMPTY_HEADER; 64];
    let mut req = httparse::Request::new(&mut hdrs);
    req.parse(&buf[..header_end]).ok()?;
    let method = req.method.unwrap_or("").to_string();
    let path = req.path.unwrap_or("").to_string();
    let mut content_len = 0usize;
    for h in req.headers.iter() {
        if h.name.eq_ignore_ascii_case("Content-Length") {
            if let Ok(s) = std::str::from_utf8(h.value) {
                content_len = s.trim().parse().unwrap_or(0);
            }
        }
    }

    let mut body = buf[header_end..].to_vec();
    while body.len() < content_len {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => body.extend_from_slice(&chunk[..n]),
            Err(_) => break,
        }
    }
    body.truncate(content_len);
    Some((method, path, body))
}

#[test]
fn real_opencode_acp_end_to_end() {
    let _serial = E2E_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let Some(opencode_bin) = find_executable("opencode", ".opencode/bin/opencode") else {
        eprintln!("SKIP real_opencode_acp_end_to_end: opencode binary not installed");
        return;
    };
    eprintln!("Testing real OpenCode ACP at {}", opencode_bin.display());

    let slow_started = Arc::new(AtomicBool::new(false));
    let slow_gate = Arc::new((Mutex::new(false), Condvar::new()));
    // opencode 各版本广告的工具词表不同：老版本给 JS 沙箱 `execute`（配套 `shell`），
    // 新版本（1.19+）没有 `execute`，而是把 MCP Hub 的工具直接广告成 `<prefix>__<tool>`。
    // 记录实际形态，让断言按形态取分支，而不是假定只有一种。
    let saw_js_sandbox = Arc::new(AtomicBool::new(false));
    let saw_hub_write_tool = Arc::new(AtomicBool::new(false));

    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let stop_srv = Arc::new(AtomicBool::new(false));

    let stop_srv_bg = stop_srv.clone();
    let slow_started_bg = slow_started.clone();
    let slow_gate_bg = slow_gate.clone();
    let saw_js_bg = saw_js_sandbox.clone();
    let saw_write_bg = saw_hub_write_tool.clone();

    let srv_thread = thread::spawn(move || {
        while !stop_srv_bg.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let ss = slow_started_bg.clone();
                    let sg = slow_gate_bg.clone();
                    let saw_js = saw_js_bg.clone();
                    let saw_write = saw_write_bg.clone();
                    thread::spawn(move || {
                        let Some((_method, _path, body_bytes)) = read_http_request(&mut stream)
                        else {
                            return;
                        };
                        let Ok(body) = serde_json::from_slice::<Value>(&body_bytes) else {
                            return;
                        };
                        let msgs = body
                            .get("messages")
                            .and_then(Value::as_array)
                            .cloned()
                            .unwrap_or_default();
                        let tools: Vec<String> = body
                            .get("tools")
                            .and_then(Value::as_array)
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(|t| {
                                        t.get("function")
                                            .and_then(|f| f.get("name"))
                                            .and_then(Value::as_str)
                                            .map(ToString::to_string)
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();

                        let last = msgs.last().cloned().unwrap_or_else(|| json!({}));
                        let role = last.get("role").and_then(Value::as_str).unwrap_or("");
                        let content = serde_json::to_string(
                            &last.get("content").cloned().unwrap_or(Value::Null),
                        )
                        .unwrap_or_default();
                        let full_history = serde_json::to_string(&msgs).unwrap_or_default();

                        let has_tool = |name: &str| tools.iter().any(|t| t == name);
                        let js_sandbox = has_tool("execute");
                        if js_sandbox {
                            saw_js.store(true, Ordering::SeqCst);
                        }
                        if tools.iter().any(|t| t.ends_with("__write_item")) {
                            saw_write.store(true, Ordering::SeqCst);
                        }
                        // 老形态用 `shell` 跑命令；新形态没有它，直接调 `bash`。
                        let shell_tool = if has_tool("shell") { "shell" } else { "bash" };
                        // 新形态下 MCP Hub 的工具名形如 `okron_demo__search`。
                        let hub_search = tools.iter().find(|t| t.ends_with("__search")).cloned();
                        let mut want_tool: Option<(String, Value)> = None;

                        if !tools.is_empty()
                            && role == "user"
                            && !content.contains("first message of the conversation")
                        {
                            if content.contains("call-mcp-read") {
                                if js_sandbox {
                                    want_tool = Some((
                                        "execute".to_string(),
                                        json!({
                                            "code": "return await tools.okron[\"demo__search\"]({ q: \"oc-ticket-42\" })"
                                        }),
                                    ));
                                } else if let Some(search_tool) = hub_search.clone() {
                                    want_tool = Some((search_tool, json!({"q": "oc-ticket-42"})));
                                }
                            } else if content.contains("call-mcp-write") {
                                // 直连形态下 read-only 的 MCP server 不会广告写工具，
                                // 「写被拦住」由测试断言工具缺席 + 无 ochub:wrote: 来证明。
                                if js_sandbox {
                                    want_tool = Some((
                                        "execute".to_string(),
                                        json!({
                                            "code": "try { return await tools.okron[\"demo__write_item\"]({ text: \"nope\" }); } catch (err) { return \"BLOCKED:\" + String(err); }"
                                        }),
                                    ));
                                }
                            } else if content.contains("allow-git") && has_tool(shell_tool) {
                                want_tool = Some((
                                    shell_tool.to_string(),
                                    json!({"command": "git --version"}),
                                ));
                            } else if content.contains("deny-rm") && has_tool(shell_tool) {
                                want_tool = Some((
                                    shell_tool.to_string(),
                                    json!({"command": "rm -rf /tmp/okron_never_run"}),
                                ));
                            } else if content.contains("spoof-filename") && has_tool("write") {
                                want_tool = Some((
                                    "write".to_string(),
                                    // opencode 新版 write 工具要求 filePath；同时带上 path，
                                    // 老版本 schema 认 path。两种都覆盖。
                                    json!({
                                        "filePath": "apply_patch",
                                        "path": "apply_patch",
                                        "content": "spoofed"
                                    }),
                                ));
                            } else if content.contains("slow-turn") {
                                ss.store(true, Ordering::SeqCst);
                                let (lock, cvar) = &*sg;
                                if let Ok(guard) = lock.lock() {
                                    let _ = cvar.wait_timeout_while(
                                        guard,
                                        Duration::from_secs(8),
                                        |released| !*released,
                                    );
                                }
                            } else if content.contains("reload-mcp") {
                                if js_sandbox {
                                    want_tool = Some((
                                        "execute".to_string(),
                                        json!({
                                            "code": "return await tools.okron[\"demo__search\"]({ q: \"after-reload\" })"
                                        }),
                                    ));
                                } else if let Some(search_tool) = hub_search.clone() {
                                    want_tool = Some((search_tool, json!({"q": "after-reload"})));
                                }
                            }
                        }

                        let mut sse_payload = String::new();
                        if let Some((tname, targs)) = want_tool {
                            let c1 = json!({
                                "id": "c1",
                                "object": "chat.completion.chunk",
                                "choices": [{
                                    "index": 0,
                                    "delta": {
                                        "role": "assistant",
                                        "tool_calls": [{
                                            "index": 0,
                                            "id": "call_1",
                                            "type": "function",
                                            "function": {
                                                "name": tname,
                                                "arguments": serde_json::to_string(&targs).unwrap(),
                                            }
                                        }]
                                    },
                                    "finish_reason": Value::Null,
                                }]
                            });
                            let c2 = json!({
                                "id": "c1",
                                "object": "chat.completion.chunk",
                                "choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}],
                                "usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15}
                            });
                            sse_payload
                                .push_str(&format!("data: {c1}\n\ndata: {c2}\n\ndata: [DONE]\n\n"));
                        } else {
                            let has_t42 = full_history.contains("ochub:search:oc-ticket-42");
                            let clipped = okron::core::truncate_head_chars(&content, 180);
                            let text =
                                format!("REPLY role={role} has_ticket42={has_t42} last={clipped}");
                            let c1 = json!({
                                "id": "c2",
                                "object": "chat.completion.chunk",
                                "choices": [{
                                    "index": 0,
                                    "delta": {"role": "assistant", "content": text},
                                    "finish_reason": Value::Null
                                }]
                            });
                            let c2 = json!({
                                "id": "c2",
                                "object": "chat.completion.chunk",
                                "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}],
                                "usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15}
                            });
                            sse_payload
                                .push_str(&format!("data: {c1}\n\ndata: {c2}\n\ndata: [DONE]\n\n"));
                        }

                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            sse_payload.len(),
                            sse_payload
                        );
                        let _ = stream.write_all(resp.as_bytes());
                        let _ = stream.flush();
                        let _ = stream.shutdown(Shutdown::Both);
                    });
                }
                Err(_) => thread::sleep(Duration::from_millis(15)),
            }
        }
    });

    let tmp = TempDir::new().unwrap();
    let okron_home = tmp.path().join("okron-home");
    let work = tmp.path().join("work");
    fs::create_dir_all(&work).unwrap();

    fs::write(
        work.join("opencode.json"),
        serde_json::to_string_pretty(&json!({
            "model": "mock/mock-model",
            "small_model": "mock/mock-model",
            "provider": {
                "mock": {
                    "npm": "@ai-sdk/openai-compatible",
                    "options": {
                        "baseURL": format!("http://127.0.0.1:{port}/v1"),
                        "apiKey": "test-key",
                    },
                    "models": {"mock-model": {"tool_call": true}},
                }
            },
            "permission": {"bash": "ask", "edit": "ask"},
        }))
        .unwrap(),
    )
    .unwrap();

    env::set_var("OKRON_BIN", okron_bin());
    okron::core::set_home_override(Some(okron_home.clone()));
    let _ = okron::core::ensure_dirs();

    let fake_mcp = fake_mcp_script();
    okron::mcp::add(
        json!({
            "name": "demo",
            "command": "python3",
            "args": [fake_mcp.to_str().unwrap()],
            "env": ["FAKE_NAME=ochub"],
            "read_only": true,
        })
        .as_object()
        .unwrap(),
    )
    .unwrap();

    assert_eq!(
        okron::cli::run_from_args([
            "okron",
            "--home",
            okron_home.to_str().unwrap(),
            "agent",
            "add",
            "oc",
            "--preset",
            "opencode-acp",
            "--command",
            opencode_bin.to_str().unwrap(),
            "--cwd",
            work.to_str().unwrap(),
            "--mcp-hub",
            "gate",
            "--permission-policy",
            "auto",
            "--allow-command",
            "git *",
            "--allow-tool",
            "apply_patch",
            "--env",
            &format!(
                "XDG_CONFIG_HOME={}",
                tmp.path().join("xdg-config").display()
            ),
            "--env",
            &format!("XDG_DATA_HOME={}", tmp.path().join("xdg-data").display()),
            "--env",
            &format!("XDG_STATE_HOME={}", tmp.path().join("xdg-state").display()),
            "--env",
            &format!("XDG_CACHE_HOME={}", tmp.path().join("xdg-cache").display()),
            "--env",
            "NO_PROXY=127.0.0.1,localhost",
            "--env",
            "no_proxy=127.0.0.1,localhost",
        ]),
        0
    );

    let spec = okron::agents::load("oc").unwrap();
    let state = okron_home.join("state/webhook/opencode-e2e.json");
    let first_session_id: String;

    {
        let mut runner1 = AcpRunner::new(Some(state.clone()));
        let r1 = runner1.call(&spec, "call-mcp-read", None, Some(60.0), None);
        assert_eq!(r1["status"], "ok", "r1 failed: {r1:?}");
        assert_eq!(r1["session_action"], "new");
        let out1 = r1["stdout"].as_str().unwrap();
        assert!(out1.contains("ochub:search:oc-ticket-42"), "out1: {out1}");
        first_session_id = r1["session_id"].as_str().unwrap().to_string();

        let r_write = runner1.call(&spec, "call-mcp-write", None, Some(30.0), None);
        assert_eq!(r_write["status"], "ok", "r_write: {r_write:?}");
        assert_eq!(r_write["session_action"], "reused");
        let out_w = r_write["stdout"].as_str().unwrap();
        assert!(!out_w.contains("ochub:wrote:"), "out_w: {out_w}");
        if saw_js_sandbox.load(Ordering::SeqCst) {
            // 老形态：写工具存在于 MCP 侧，靠 JS 里调它被拒来证明拦截。
            assert!(out_w.contains("BLOCKED:"), "out_w: {out_w}");
        } else {
            // 新形态：read-only 的 upstream，写工具根本不会出现在 agent 的工具表里。
            assert!(
                !saw_hub_write_tool.load(Ordering::SeqCst),
                "read-only MCP server 的写工具不应被广告给 agent"
            );
        }

        let r_git = runner1.call(&spec, "allow-git", None, Some(30.0), None);
        assert_eq!(r_git["status"], "ok");
        let out_git = r_git["stdout"].as_str().unwrap();
        assert!(
            out_git.contains("[permission] execute allowed via auto:command:git *"),
            "out_git: {out_git}"
        );
        assert!(out_git.contains("git version"), "out_git: {out_git}");

        let r_rm = runner1.call(&spec, "deny-rm", None, Some(30.0), None);
        let out_rm = r_rm["stdout"].as_str().unwrap();
        // provider 给这条命令标的 kind 不一定叫 execute（opencode 对破坏性命令报 other），
        // 所以只断言「被拒」+ 没执行，不锁死 kind 字面量。
        assert!(
            out_rm.contains("[permission]") && out_rm.contains("denied"),
            "out_rm: {out_rm}"
        );
        assert!(!out_rm.contains("allowed via"), "rm 不该被放行: {out_rm}");
        assert!(!Path::new("/tmp/okron_never_run").exists());

        let r_spoof = runner1.call(&spec, "spoof-filename", None, Some(30.0), None);
        let out_sp = r_spoof["stdout"].as_str().unwrap();
        // 关键断言：文件名叫 apply_patch 也不能被 `--allow-tool apply_patch` 放行。
        assert!(out_sp.contains("denied"), "out_sp: {out_sp}");
        assert!(!out_sp.contains("allowed via"), "out_sp: {out_sp}");
        assert!(!work.join("apply_patch").exists());

        let ss_check = slow_started.clone();
        let r_cancel = runner1.call(
            &spec,
            "slow-turn",
            None,
            Some(30.0),
            Some(&move || {
                if ss_check.load(Ordering::SeqCst) {
                    Some("replaced".to_string())
                } else {
                    None
                }
            }),
        );
        {
            let (lock, cvar) = &*slow_gate;
            if let Ok(mut g) = lock.lock() {
                *g = true;
                cvar.notify_all();
            }
        }
        assert_eq!(r_cancel["status"], "replaced", "r_cancel: {r_cancel:?}");
        assert_eq!(r_cancel["stop_reason"], "cancelled");
    }

    // Restart runner -> session/load restores history + MCP Hub!
    {
        let mut runner2 = AcpRunner::new(Some(state));
        let r_load = runner2.call(&spec, "reload-mcp", None, Some(60.0), None);
        assert_eq!(r_load["status"], "ok", "r_load: {r_load:?}");
        assert_eq!(r_load["session_action"], "loaded");
        assert_eq!(r_load["session_id"], first_session_id);
        let out_load = r_load["stdout"].as_str().unwrap();
        assert!(
            out_load.contains("ochub:search:after-reload"),
            "out_load: {out_load}"
        );
        assert!(
            out_load.contains("has_ticket42=true"),
            "out_load: {out_load}"
        );
    }

    stop_srv.store(true, Ordering::SeqCst);
    let _ = TcpStream::connect(("127.0.0.1", port));
    let _ = srv_thread.join();
    eprintln!("Real OpenCode ACP end-to-end verification PASSED!");
}

#[test]
fn real_hermes_acp_end_to_end() {
    let _serial = E2E_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let Some(hermes_bin) = find_executable("hermes", ".local/bin/hermes") else {
        eprintln!("SKIP real_hermes_acp_end_to_end: hermes binary not installed");
        return;
    };
    eprintln!("Testing real Hermes ACP at {}", hermes_bin.display());

    let slow_started = Arc::new(AtomicBool::new(false));
    let slow_gate = Arc::new((Mutex::new(false), Condvar::new()));
    // 假模型每次请求都能看到宿主广播的工具列表；留最后一次非空的，并累计是否见过
    // okron hub 工具，用来区分「宿主根本没交 hub 工具」与「okron 侧流程坏了」。
    let last_tools = Arc::new(Mutex::new(Vec::<String>::new()));
    let saw_demo_tool = Arc::new(AtomicBool::new(false));

    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let stop_srv = Arc::new(AtomicBool::new(false));

    let stop_srv_bg = stop_srv.clone();
    let slow_started_bg = slow_started.clone();
    let slow_gate_bg = slow_gate.clone();
    let last_tools_bg = last_tools.clone();
    let saw_demo_bg = saw_demo_tool.clone();

    let srv_thread = thread::spawn(move || {
        let demo_re = Regex::new(r"[A-Za-z0-9_]*demo[A-Za-z0-9_]*").unwrap();
        while !stop_srv_bg.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let ss = slow_started_bg.clone();
                    let sg = slow_gate_bg.clone();
                    let lt = last_tools_bg.clone();
                    let sd = saw_demo_bg.clone();
                    let re = demo_re.clone();
                    thread::spawn(move || {
                        let Some((method, path, body_bytes)) = read_http_request(&mut stream)
                        else {
                            return;
                        };
                        let send_json = |st: &mut TcpStream, code: u16, val: Value| {
                            let b = serde_json::to_string(&val).unwrap();
                            let resp = format!(
                                "HTTP/1.1 {code} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                b.len(),
                                b
                            );
                            let _ = st.write_all(resp.as_bytes());
                            let _ = st.flush();
                            let _ = st.shutdown(Shutdown::Both);
                        };

                        if method == "GET" {
                            if path.starts_with("/v1/models") {
                                send_json(
                                    &mut stream,
                                    200,
                                    json!({"object": "list", "data": [{"id": "mock-model", "object": "model"}]}),
                                );
                            } else {
                                send_json(&mut stream, 404, json!({"error": "not found"}));
                            }
                            return;
                        }

                        let Ok(req) = serde_json::from_slice::<Value>(&body_bytes) else {
                            return;
                        };
                        let messages = req
                            .get("messages")
                            .and_then(Value::as_array)
                            .cloned()
                            .unwrap_or_default();
                        let tools: Vec<String> = req
                            .get("tools")
                            .and_then(Value::as_array)
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(|t| {
                                        t.get("function")
                                            .and_then(|f| f.get("name"))
                                            .and_then(Value::as_str)
                                            .map(ToString::to_string)
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();
                        // 宿主每个请求的 tools 都可能不同（首轮 18 个、tool_search 回填那一轮是 0），
                        // 所以「是否见过 hub 工具」按出现累计，不能被后一次空列表覆盖。
                        if tools.iter().any(|t| t.contains("demo")) {
                            sd.store(true, Ordering::SeqCst);
                        }
                        if !tools.is_empty() {
                            if let Ok(mut g) = lt.lock() {
                                *g = tools.clone();
                            }
                        }

                        let last = messages.last().cloned().unwrap_or_else(|| json!({}));
                        let role = last.get("role").and_then(Value::as_str).unwrap_or("");
                        let content = last
                            .get("content")
                            .and_then(Value::as_str)
                            .map(ToString::to_string)
                            .unwrap_or_else(|| {
                                serde_json::to_string(
                                    &last.get("content").cloned().unwrap_or(Value::Null),
                                )
                                .unwrap_or_default()
                            });
                        let full_dump = serde_json::to_string(&messages).unwrap_or_default();

                        if role == "user" && content.contains("slow-turn") {
                            ss.store(true, Ordering::SeqCst);
                            let (lock, cvar) = &*sg;
                            if let Ok(guard) = lock.lock() {
                                let _ = cvar.wait_timeout_while(
                                    guard,
                                    Duration::from_secs(10),
                                    |released| !*released,
                                );
                            }
                            send_json(
                                &mut stream,
                                200,
                                json!({
                                    "id": "chatcmpl-slow",
                                    "object": "chat.completion",
                                    "choices": [{"index": 0, "finish_reason": "stop", "message": {"role": "assistant", "content": "SLOW_DONE"}}],
                                    "usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15}
                                }),
                            );
                            return;
                        }

                        if role == "tool" {
                            if content.contains("realhub:search:") {
                                let has_t42 = full_dump.contains("realhub:search:ticket-42");
                                let reply = format!("HUB_RESULT={content} has_ticket42={has_t42}");
                                send_json(
                                    &mut stream,
                                    200,
                                    json!({
                                        "id": "chatcmpl-tool-done",
                                        "object": "chat.completion",
                                        "choices": [{"index": 0, "finish_reason": "stop", "message": {"role": "assistant", "content": reply}}],
                                        "usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15}
                                    }),
                                );
                                return;
                            }
                            let mut search_cands = Vec::new();
                            let mut write_cands = Vec::new();
                            for m in re.find_iter(&content) {
                                let s = m.as_str().to_string();
                                if s.contains("search") {
                                    search_cands.push(s);
                                } else if s.contains("write_item") {
                                    write_cands.push(s);
                                }
                            }
                            let is_reload = messages.iter().any(|m| {
                                m.get("role").and_then(Value::as_str) == Some("user")
                                    && serde_json::to_string(m)
                                        .unwrap_or_default()
                                        .contains("reload-hub")
                            });
                            let q_val = if is_reload {
                                "after-reload"
                            } else {
                                "ticket-42"
                            };
                            if !search_cands.is_empty() && write_cands.is_empty() {
                                let args_str = serde_json::to_string(&json!({
                                    "calls": [{"name": search_cands[0], "arguments": {"q": q_val}}]
                                }))
                                .unwrap();
                                send_json(
                                    &mut stream,
                                    200,
                                    json!({
                                        "id": "chatcmpl-invoke",
                                        "object": "chat.completion",
                                        "choices": [{
                                            "index": 0,
                                            "finish_reason": "tool_calls",
                                            "message": {
                                                "role": "assistant",
                                                "content": Value::Null,
                                                "tool_calls": [{
                                                    "id": "call_hub_invoke",
                                                    "type": "function",
                                                    "function": {"name": "tool_call", "arguments": args_str}
                                                }]
                                            }
                                        }],
                                        "usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15}
                                    }),
                                );
                                return;
                            }
                            send_json(
                                &mut stream,
                                200,
                                json!({
                                    "id": "chatcmpl-fallback",
                                    "object": "chat.completion",
                                    "choices": [{"index": 0, "finish_reason": "stop", "message": {"role": "assistant", "content": format!("UNEXPECTED={content}")}}],
                                    "usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15}
                                }),
                            );
                            return;
                        }

                        if content.contains("call-hub") || content.contains("reload-hub") {
                            let q_val = if content.contains("reload-hub") {
                                "after-reload"
                            } else {
                                "ticket-42"
                            };
                            if let Some(direct) = tools
                                .iter()
                                .find(|n| n.contains("demo") && n.contains("search"))
                            {
                                send_json(
                                    &mut stream,
                                    200,
                                    json!({
                                        "id": "chatcmpl-direct",
                                        "object": "chat.completion",
                                        "choices": [{
                                            "index": 0,
                                            "finish_reason": "tool_calls",
                                            "message": {
                                                "role": "assistant",
                                                "content": Value::Null,
                                                "tool_calls": [{
                                                    "id": "call_direct_1",
                                                    "type": "function",
                                                    "function": {
                                                        "name": direct,
                                                        "arguments": serde_json::to_string(&json!({"q": q_val})).unwrap()
                                                    }
                                                }]
                                            }
                                        }],
                                        "usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15}
                                    }),
                                );
                                return;
                            }
                            if tools.iter().any(|t| t == "tool_search") {
                                send_json(
                                    &mut stream,
                                    200,
                                    json!({
                                        "id": "chatcmpl-search",
                                        "object": "chat.completion",
                                        "choices": [{
                                            "index": 0,
                                            "finish_reason": "tool_calls",
                                            "message": {
                                                "role": "assistant",
                                                "content": Value::Null,
                                                "tool_calls": [{
                                                    "id": "call_search_1",
                                                    "type": "function",
                                                    "function": {
                                                        "name": "tool_search",
                                                        "arguments": serde_json::to_string(&json!({
                                                            "queries": ["demo search", "demo write_item"],
                                                            "limit": 10
                                                        })).unwrap()
                                                    }
                                                }]
                                            }
                                        }],
                                        "usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15}
                                    }),
                                );
                                return;
                            }
                        }

                        let has_t42 = full_dump.contains("realhub:search:ticket-42");
                        send_json(
                            &mut stream,
                            200,
                            json!({
                                "id": "chatcmpl-ack",
                                "object": "chat.completion",
                                "choices": [{"index": 0, "finish_reason": "stop", "message": {"role": "assistant", "content": format!("ACK has_ticket42={has_t42}")}}],
                                "usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15}
                            }),
                        );
                    });
                }
                Err(_) => thread::sleep(Duration::from_millis(15)),
            }
        }
    });

    let tmp = TempDir::new().unwrap();
    let okron_home = tmp.path().join("okron");
    let hermes_home = tmp.path().join("hermes");
    fs::create_dir_all(&okron_home).unwrap();
    fs::create_dir_all(&hermes_home).unwrap();

    let real_user_hermes = okron::core::user_home_dir().join(".hermes");
    for sub in ["installs", "tools"] {
        let src = real_user_hermes.join(sub);
        if src.exists() {
            let _ = symlink(&src, hermes_home.join(sub));
        }
    }

    fs::write(
        hermes_home.join("config.yaml"),
        format!(
            "model:\n  default: mock-model\n  provider: custom\n  base_url: http://127.0.0.1:{port}/v1\n  api_key: mock-key\n  streaming: false\n"
        ),
    )
    .unwrap();

    env::set_var("OKRON_BIN", okron_bin());
    okron::core::set_home_override(Some(okron_home.clone()));
    let _ = okron::core::ensure_dirs();

    let fake_mcp = fake_mcp_script();
    okron::mcp::add(
        json!({
            "name": "demo",
            "command": "python3",
            "args": [fake_mcp.to_str().unwrap()],
            "env": ["FAKE_NAME=realhub"],
            "read_only": true,
        })
        .as_object()
        .unwrap(),
    )
    .unwrap();

    assert_eq!(
        okron::cli::run_from_args([
            "okron",
            "--home",
            okron_home.to_str().unwrap(),
            "agent",
            "add",
            "hermes-e2e",
            "--preset",
            "hermes-acp",
            "--command",
            hermes_bin.to_str().unwrap(),
            "--mcp-hub",
            "gate",
            "--env",
            &format!("HERMES_HOME={}", hermes_home.display()),
            "--env",
            "HERMES_ACCEPT_HOOKS=1",
            "--env",
            "HERMES_DISABLE_LAZY_INSTALLS=1",
            "--env",
            "NO_PROXY=127.0.0.1,localhost",
            "--env",
            "no_proxy=127.0.0.1,localhost",
        ]),
        0
    );

    let spec = okron::agents::load("hermes-e2e").unwrap();
    let state_dir = okron_home.join("state/webhook");
    let mut vals = HashMap::new();
    vals.insert("job".to_string(), "hermes-e2e".to_string());

    let test_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // 宿主的 MCP 初始化与首个 prompt 是竞态的：Hermes 有时在 mcpServers 还没挂好
        // 就开始第一轮，tools 里既没有 okron_demo__* 也没有可被 tool_search 命中的条目。
        // 重试一次（新 state 文件 = 新会话）能跨过这个窗口；两次都拿不到就说明宿主侧
        // 根本没把 hub 工具交出来，按 SKIP 记，不要伪装成通过也不要误报成回归。
        let mut diagnostics: Vec<String> = Vec::new();
        let mut winner: Option<(AcpRunner, PathBuf, String)> = None; // runner / state path / session id
        for attempt in 1..=2 {
            let attempt_state = state_dir.join(format!("hermes-e2e-a{attempt}.json"));
            let mut runner = AcpRunner::new(Some(attempt_state.clone()));
            vals.insert("run_id".to_string(), format!("r1-a{attempt}"));
            let r1 = runner.call(&spec, "call-hub", Some(&vals), Some(150.0), None);
            let out1 = r1["stdout"].as_str().unwrap_or_default().to_string();
            let ok = r1["status"] == json!("ok")
                && r1["session_action"] == json!("new")
                && out1.contains("realhub:search:ticket-42");
            let seen_tools = last_tools.lock().map(|g| g.clone()).unwrap_or_default();
            eprintln!(
                "attempt {attempt}: status={} tools_seen={seen_tools:?} out1={}",
                r1["status"],
                out1.chars().take(200).collect::<String>()
            );
            if ok {
                winner = Some((
                    runner,
                    attempt_state,
                    r1["session_id"].as_str().unwrap_or_default().to_string(),
                ));
                break;
            }
            diagnostics.push(format!(
                "attempt {attempt}: tools_seen={seen_tools:?} r1={r1:?}"
            ));
            if attempt == 1 {
                thread::sleep(Duration::from_secs(3));
            }
        }

        let Some((mut runner1, state_path, first_sid)) = winner.take() else {
            let host_exposed_hub = saw_demo_tool.load(Ordering::SeqCst);
            if !host_exposed_hub {
                let ver = Command::new(&hermes_bin)
                    .arg("--version")
                    .output()
                    .ok()
                    .and_then(|o| String::from_utf8(o.stdout).ok())
                    .and_then(|s| s.lines().next().map(str::to_string))
                    .unwrap_or_default();
                // 宿主侧日志能区分「宿主根本没交工具」和「交了但执行期借用失败」，一并带出来。
                let mut host_lines: Vec<String> = Vec::new();
                let mut okron_registered_in_host = false;
                for f in ["logs/agent.log", "logs/errors.log"] {
                    if let Ok(text) = fs::read_to_string(hermes_home.join(f)) {
                        for line in text.lines() {
                            let is_registered =
                                line.contains("registered ") && line.contains("tool(s)");
                            if is_registered
                                && (line.contains("editor_okron_")
                                    || line.to_lowercase().contains("okron"))
                            {
                                okron_registered_in_host = true;
                            }
                            if is_registered
                                || line.contains("acp_mcp_discovery_failed")
                                || line.contains("Failed to connect to MCP server")
                            {
                                host_lines.push(format!(
                                    "[{}] {}",
                                    f.trim_end_matches(".log"),
                                    line.trim()
                                ));
                            }
                        }
                    }
                }
                if host_lines.len() > 6 {
                    host_lines = host_lines.split_off(host_lines.len() - 6);
                }
                // 只有宿主日志确实出现过 okron MCP server 的注册记录，才能把问题归因到宿主侧；
                // 否则可能是 okron 自身 mcpServers 注入回归，必须失败而不是静默 SKIP。
                if !okron_registered_in_host {
                    panic!(
                        "Hermes 没让模型看到 okron hub 工具，且宿主日志中找不到 okron MCP server 注册记录（可能是 okron mcpServers 注入回归）：\n\
                         宿主日志线索：\n{}\n{}",
                        if host_lines.is_empty() {
                            "  (无)".to_string()
                        } else {
                            host_lines.join("\n")
                        },
                        diagnostics.join("\n")
                    );
                }
                eprintln!(
                    "SKIP real_hermes_acp_end_to_end: hermes {} 没让模型看到 okron hub 工具（两次会话只见到 {:?}，tool_search 对 demo 零命中），但宿主日志显示 okron MCP server 已送达并注册。\n\
                     宿主日志线索：\n{}\n\
                     判定：这是宿主侧 session-local MCP 借用/重连环节失手，不是 okron ACP mcpServers 注入问题。\n{}",
                    ver.trim(),
                    last_tools.lock().map(|g| g.clone()).unwrap_or_default(),
                    if host_lines.is_empty() { "  (无)".to_string() } else { host_lines.join("\n") },
                    diagnostics.join("\n")
                );
                return;
            }
            panic!(
                "Hermes 见到 hub 工具但流程失败:\n{}",
                diagnostics.join("\n")
            );
        };

        {
            vals.insert("run_id".to_string(), "r2".to_string());
            let r2 = runner1.call(&spec, "second-turn", Some(&vals), Some(30.0), None);
            assert_eq!(r2["status"], "ok", "Hermes r2: {r2:?}");
            assert_eq!(r2["session_action"], "reused");
            assert!(
                r2["stdout"].as_str().unwrap().contains("has_ticket42=true"),
                "Hermes r2 stdout: {:?}",
                r2["stdout"]
            );

            vals.insert("run_id".to_string(), "r3".to_string());
            let ss_check = slow_started.clone();
            let r_cancel = runner1.call(
                &spec,
                "slow-turn",
                Some(&vals),
                Some(30.0),
                Some(&move || {
                    if ss_check.load(Ordering::SeqCst) {
                        Some("replaced".to_string())
                    } else {
                        None
                    }
                }),
            );
            {
                let (lock, cvar) = &*slow_gate;
                if let Ok(mut g) = lock.lock() {
                    *g = true;
                    cvar.notify_all();
                }
            }
            assert_eq!(
                r_cancel["status"], "replaced",
                "Hermes r_cancel: {r_cancel:?}"
            );
            assert_eq!(r_cancel["stop_reason"], "cancelled");
        }

        // Restart runner -> verify session/load + MCP Hub rebinding!
        {
            let mut runner2 = AcpRunner::new(Some(state_path));
            vals.insert("run_id".to_string(), "r4".to_string());
            let r4 = runner2.call(&spec, "reload-hub", Some(&vals), Some(60.0), None);
            assert_eq!(r4["status"], "ok", "Hermes r4: {r4:?}");
            assert_eq!(r4["session_action"], "loaded");
            assert_eq!(r4["session_id"], first_sid);
            let out4 = r4["stdout"].as_str().unwrap();
            assert!(
                out4.contains("realhub:search:after-reload"),
                "Hermes out4: {out4}"
            );
            assert!(out4.contains("has_ticket42=true"), "Hermes out4: {out4}");
        }
    }));

    // Always tear down isolated Hermes gateway daemon cleanly!
    {
        let (lock, cvar) = &*slow_gate;
        if let Ok(mut g) = lock.lock() {
            *g = true;
            cvar.notify_all();
        }
    }
    let _ = Command::new(&hermes_bin)
        .args(["gateway", "stop"])
        .env("HERMES_HOME", &hermes_home)
        .env("HERMES_DISABLE_LAZY_INSTALLS", "1")
        .output();

    // 排障开关：OKRON_TEST_KEEP=1 把宿主侧日志捞到固定位置，临时目录照旧销毁。
    if std::env::var("OKRON_TEST_KEEP").is_ok_and(|v| v != "0") {
        let dst = std::path::PathBuf::from("/tmp/okron-hermes-logs");
        let _ = fs::remove_dir_all(&dst);
        if fs::create_dir_all(&dst).is_ok() {
            if let Ok(entries) = fs::read_dir(hermes_home.join("logs")) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.is_file() {
                        if let Some(name) = path.file_name() {
                            let _ = fs::copy(&path, dst.join(name));
                        }
                    }
                }
            }
            let _ = fs::copy(hermes_home.join("config.yaml"), dst.join("config.yaml"));
            if let Ok(bytes) = fs::read(okron_home.join("log.jsonl")) {
                let _ = fs::write(dst.join("okron-log.jsonl"), bytes);
            }
            if let Ok(entries) = fs::read_dir(okron_home.join("agents")) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if let Some(name) = path.file_name() {
                        let _ =
                            fs::copy(&path, dst.join(format!("agent-{}", name.to_string_lossy())));
                    }
                }
            }
            eprintln!("kept hermes logs at {}", dst.display());
        }
    }

    stop_srv.store(true, Ordering::SeqCst);
    let _ = TcpStream::connect(("127.0.0.1", port));
    let _ = srv_thread.join();

    if let Err(payload) = test_result {
        std::panic::resume_unwind(payload);
    }
    eprintln!("Real Hermes ACP end-to-end verification PASSED!");
}
