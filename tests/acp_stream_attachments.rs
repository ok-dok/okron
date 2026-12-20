use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

fn okron_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_okron"))
}

fn fake_acp_script() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("fake_acp.py")
}

fn run_cmd(home: &Path, args: &[&str]) -> Output {
    Command::new(okron_bin())
        .env("OKRON_HOME", home)
        .env_remove("OKCRON_HOME")
        .env_remove("OKDO_HOME")
        .args(args)
        .output()
        .expect("failed to run okron")
}

fn setup_agent(home: &Path) {
    let add = run_cmd(
        home,
        &[
            "agent",
            "add",
            "peer",
            "--protocol",
            "acp",
            "--command",
            "python3",
            "--args",
            fake_acp_script().to_str().unwrap(),
            "--timeout",
            "5",
        ],
    );
    assert!(
        add.status.success(),
        "agent add failed: {}",
        String::from_utf8_lossy(&add.stderr)
    );
}

fn parse_stdout_json_tail(stdout: &str) -> Value {
    // `agent test --exec` 先打印 preview JSON 再打印 summary JSON，取最后一个顶层对象。
    let mut depth = 0i32;
    let mut start = None;
    let mut in_str = false;
    let mut esc = false;
    let mut last = None;
    for (idx, ch) in stdout.char_indices() {
        if in_str {
            if esc {
                esc = false;
            } else if ch == '\\' {
                esc = true;
            } else if ch == '"' {
                in_str = false;
            }
            continue;
        }
        match ch {
            '"' => in_str = true,
            '{' => {
                if depth == 0 {
                    start = Some(idx);
                }
                depth += 1;
            }
            '}' => {
                depth -= 1;
                if depth == 0 {
                    if let Some(s) = start.take() {
                        if let Ok(v) = serde_json::from_str::<Value>(&stdout[s..=idx]) {
                            last = Some(v);
                        }
                    }
                }
            }
            _ => {}
        }
    }
    last.expect("no JSON object in stdout")
}

#[test]
fn acp_stream_emits_progress_lines_and_attachment_metadata_without_raw_data() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    setup_agent(&home);

    let out = run_cmd(
        &home,
        &[
            "agent",
            "test",
            "peer",
            "--exec",
            "--stream",
            "--prompt",
            "attachments",
        ],
    );
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);

    // 流式 stderr 按事件顺序出现，且只展示占位符/元数据。
    let expected_lines = [
        "[message] [image image/png]",
        "[message] [resource_link report.md file:///tmp/report.md]",
        "[message] [resource file:///tmp/doc.txt] resource body",
        "[tool] audio tool (execute/pending)",
        "[tool] tool-audio completed [audio audio/wav]",
        "[message]  done",
    ];
    let mut cursor = 0usize;
    for line in expected_lines {
        let pos = stderr[cursor..]
            .find(line)
            .unwrap_or_else(|| panic!("missing stream line {line:?} in stderr: {stderr}"));
        cursor += pos + line.len();
    }
    assert!(!stderr.contains("[thought]"), "stderr: {stderr}");
    for raw in ["aGVsbG8=", "UklGRg=="] {
        assert!(
            !stderr.contains(raw),
            "raw attachment data leaked to stderr: {stderr}"
        );
        assert!(
            !stdout.contains(raw),
            "raw attachment data leaked to stdout: {stdout}"
        );
    }

    let summary = parse_stdout_json_tail(&stdout);
    assert_eq!(summary["status"], "ok");
    assert!(summary["stdout"]
        .as_str()
        .unwrap()
        .contains("[image image/png]"));
    let attachments = summary["attachments"]
        .as_array()
        .expect("attachments array");
    assert_eq!(attachments.len(), 4, "attachments: {attachments:?}");
    assert_eq!(attachments[0]["type"], "image");
    assert_eq!(attachments[0]["mime_type"], "image/png");
    assert_eq!(attachments[0]["size_bytes"], 5);
    assert!(attachments[0].get("data").is_none());
    assert_eq!(attachments[1]["type"], "resource_link");
    assert_eq!(attachments[1]["uri"], "file:///tmp/report.md");
    assert_eq!(attachments[1]["name"], "report.md");
    assert_eq!(attachments[1]["title"], "Report");
    assert_eq!(attachments[2]["type"], "resource");
    assert_eq!(attachments[2]["uri"], "file:///tmp/doc.txt");
    assert_eq!(attachments[2]["text_chars"], 13);
    assert!(attachments[2].get("text").is_none());
    assert_eq!(attachments[3]["type"], "audio");
    assert_eq!(attachments[3]["mime_type"], "audio/wav");
    assert!(attachments[3].get("data").is_none());

    // 不带 --stream 时不向 stderr 打印事件流，但附件元数据仍在 summary 中。
    let quiet = run_cmd(
        &home,
        &["agent", "test", "peer", "--exec", "--prompt", "attachments"],
    );
    assert!(quiet.status.success());
    let quiet_err = String::from_utf8_lossy(&quiet.stderr);
    assert!(
        !quiet_err.contains("[message]"),
        "quiet stderr: {quiet_err}"
    );
    let quiet_summary = parse_stdout_json_tail(&String::from_utf8_lossy(&quiet.stdout));
    assert_eq!(quiet_summary["attachments"].as_array().unwrap().len(), 4);
}

#[test]
fn acp_job_run_record_persists_attachment_metadata() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    setup_agent(&home);
    let add = run_cmd(
        &home,
        &[
            "job",
            "add",
            "attachjob",
            "--schedule",
            "every 5m",
            "--agent",
            "peer",
            "--prompt",
            "attachments",
        ],
    );
    assert!(
        add.status.success(),
        "job add failed: {}",
        String::from_utf8_lossy(&add.stderr)
    );
    let run = run_cmd(&home, &["job", "run", "attachjob", "--force"]);
    assert!(
        run.status.success(),
        "job run failed: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    let run_dir = home.join("runs").join("attachjob");
    let mut files: Vec<PathBuf> = fs::read_dir(&run_dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("json"))
        .collect();
    files.sort();
    assert_eq!(files.len(), 1, "expected one run record: {files:?}");
    let record: Value = serde_json::from_str(&fs::read_to_string(&files[0]).unwrap()).unwrap();
    assert_eq!(record["status"], "ok");
    assert_eq!(record["attachments"].as_array().unwrap().len(), 4);
    assert!(!record["stdout_tail"]
        .as_str()
        .unwrap()
        .contains("[audio audio/wav]"));
    let text = record.to_string();
    assert!(!text.contains("aGVsbG8=") && !text.contains("UklGRg=="));
}
