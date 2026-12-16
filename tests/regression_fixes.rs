use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

fn okron_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_okron"))
}

fn run_cmd(home: &Path, args: &[&str]) -> Output {
    Command::new(okron_bin())
        .env("OKRON_HOME", home)
        .env_remove("OKCRON_HOME")
        .env_remove("OKDO_HOME")
        .args(args)
        .output()
        .expect("failed to run okron binary")
}

#[test]
fn invalid_schedules_and_path_names_are_rejected_without_touching_files() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    assert!(run_cmd(&home, &["init"]).status.success());

    // every 0m 必须被拒绝，不能再写入一个随后被静默忽略的无效任务
    let zero = run_cmd(
        &home,
        &[
            "job",
            "add",
            "bad",
            "--schedule",
            "every 0m",
            "--prompt",
            "hi",
        ],
    );
    assert!(!zero.status.success());
    let zero_err = String::from_utf8_lossy(&zero.stderr);
    assert!(zero_err.contains("at least 1"), "stderr: {zero_err}");

    // 间隔乘法溢出必须返回错误而不是 panic
    let huge = run_cmd(
        &home,
        &[
            "job",
            "add",
            "huge",
            "--schedule",
            "every 9000000000000000000m",
            "--prompt",
            "hi",
        ],
    );
    assert!(!huge.status.success());
    let huge_err = String::from_utf8_lossy(&huge.stderr);
    assert!(huge_err.contains("too large"), "stderr: {huge_err}");
    assert!(!huge_err.contains("panicked"), "stderr: {huge_err}");

    // 合法间隔仍然可以创建并正常列出
    assert!(run_cmd(
        &home,
        &[
            "job",
            "add",
            "good",
            "--schedule",
            "every 1m",
            "--prompt",
            "hi"
        ]
    )
    .status
    .success());
    let list = run_cmd(&home, &["job", "list"]);
    assert!(String::from_utf8_lossy(&list.stdout).contains("good"));

    // --- 路径穿越：绝对路径 / ../ 不得读写或删除 jobs/agents/mcp/runs 之外的文件 ---
    let victim_dir = tmp.path().join("victim");
    fs::create_dir_all(&victim_dir).unwrap();
    let victim_agent = victim_dir.join("victim-agent.json");
    let victim_mcp = victim_dir.join("victim-mcp.json");
    let victim_job = victim_dir.join("victim-job.json");
    let run_a = victim_dir.join("run-a.json");
    let run_b = victim_dir.join("run-b.json");
    for p in [&victim_agent, &victim_mcp, &victim_job, &run_a, &run_b] {
        fs::write(p, "{\"keep\":true}\n").unwrap();
    }

    let victim_agent_no_ext = victim_agent.with_extension("");
    let agent_rm = run_cmd(
        &home,
        &["agent", "remove", victim_agent_no_ext.to_str().unwrap()],
    );
    assert!(!String::from_utf8_lossy(&agent_rm.stdout).contains("removed"));
    assert!(victim_agent.is_file());

    let victim_mcp_no_ext = victim_mcp.with_extension("");
    let mcp_rm = run_cmd(
        &home,
        &["mcp", "remove", victim_mcp_no_ext.to_str().unwrap()],
    );
    assert!(!String::from_utf8_lossy(&mcp_rm.stdout).contains("removed"));
    assert!(victim_mcp.is_file());

    let victim_job_no_ext = victim_job.with_extension("");
    let job_rm = run_cmd(
        &home,
        &["job", "remove", victim_job_no_ext.to_str().unwrap()],
    );
    assert!(!String::from_utf8_lossy(&job_rm.stdout).contains("removed"));
    assert!(victim_job.is_file());

    // 相对穿越：先放一个合法的 agent 配置，然后尝试用 job remove/pause 删除或改写它
    let home_agent = home.join("agents").join("keep.json");
    fs::write(&home_agent, "{\"name\":\"keep\",\"command\":\"echo\"}\n").unwrap();
    let before = fs::read_to_string(&home_agent).unwrap();
    let rel_rm = run_cmd(&home, &["job", "remove", "../agents/keep"]);
    assert!(!String::from_utf8_lossy(&rel_rm.stdout).contains("removed"));
    assert_eq!(fs::read_to_string(&home_agent).unwrap(), before);
    let rel_pause = run_cmd(&home, &["job", "pause", "../agents/keep"]);
    assert!(!rel_pause.status.success());
    assert_eq!(fs::read_to_string(&home_agent).unwrap(), before);

    // runs prune --job <绝对目录> 曾会删除该目录下除最新 keep 外的所有 json
    let prune = run_cmd(
        &home,
        &[
            "runs",
            "prune",
            "--job",
            victim_dir.to_str().unwrap(),
            "--keep",
            "0",
        ],
    );
    assert!(
        !prune.status.success(),
        "stdout: {}",
        String::from_utf8_lossy(&prune.stdout)
    );
    assert!(run_a.is_file() && run_b.is_file());

    // job logs 不能读取任意目录下的 json
    let logs = run_cmd(&home, &["job", "logs", victim_dir.to_str().unwrap()]);
    assert!(logs.status.success());
    assert!(String::from_utf8_lossy(&logs.stdout).contains("no runs yet"));
}
