//! 统一子进程组执行器：独立进程组、异步 stdin、有界尾部采集、无条件进程组回收与消亡探测。

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

pub const DEFAULT_MAX_CAPTURE_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct ProcessOutput {
    pub ok: bool,
    pub timed_out: bool,
    pub interrupted: Option<String>,
    pub returncode: i32,
    pub stdout: String,
    pub stderr: String,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
    pub ms: u64,
    pub cleanup_unconfirmed: bool,
}

fn trim_leading_utf8_cont(buf: &[u8]) -> &[u8] {
    let mut start = 0usize;
    while start < buf.len() && start < 3 && (buf[start] & 0b1100_0000) == 0b1000_0000 {
        start += 1;
    }
    &buf[start..]
}

fn read_tail_bounded<R: Read>(mut reader: R, max_bytes: usize) -> (String, bool) {
    if max_bytes == 0 {
        let mut sink = [0u8; 8192];
        loop {
            match reader.read(&mut sink) {
                Ok(0) | Err(_) => break,
                Ok(_) => continue,
            }
        }
        return (String::new(), false);
    }
    let mut ring: VecDeque<u8> = VecDeque::with_capacity(max_bytes.min(64 * 1024));
    let mut truncated = false;
    let mut chunk = [0u8; 8192];
    loop {
        match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                if n >= max_bytes {
                    ring.clear();
                    ring.extend(&chunk[n - max_bytes..n]);
                    truncated = true;
                } else {
                    let overflow = (ring.len() + n).saturating_sub(max_bytes);
                    if overflow > 0 {
                        for _ in 0..overflow {
                            ring.pop_front();
                        }
                        truncated = true;
                    }
                    ring.extend(&chunk[..n]);
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    let raw: Vec<u8> = ring.into_iter().collect();
    let slice = if truncated {
        trim_leading_utf8_cont(&raw)
    } else {
        &raw
    };
    (String::from_utf8_lossy(slice).into_owned(), truncated)
}

/// 探测进程组是否仍存在存活成员（`kill(-pgid, 0) == 0`）。
pub fn process_group_alive(pgid: i32) -> bool {
    if pgid <= 1 {
        return false;
    }
    unsafe { libc::kill(-pgid, 0) == 0 }
}

/// 无条件向整个进程组发送 `SIGTERM`，在 `grace` 内仍存活则发送 `SIGKILL`；返回 `cleanup_unconfirmed`。
pub fn kill_process_group(pgid: i32, grace: Duration) -> bool {
    if pgid <= 1 {
        return false;
    }
    unsafe {
        libc::killpg(pgid, libc::SIGTERM);
    }
    let deadline = Instant::now() + grace;
    while Instant::now() < deadline {
        if !process_group_alive(pgid) {
            return false;
        }
        thread::sleep(Duration::from_millis(10));
    }
    unsafe {
        libc::killpg(pgid, libc::SIGKILL);
    }
    let kill_deadline = Instant::now() + Duration::from_millis(150);
    while Instant::now() < kill_deadline {
        if !process_group_alive(pgid) {
            return false;
        }
        thread::sleep(Duration::from_millis(10));
    }
    process_group_alive(pgid)
}

/// 执行带独立进程组、异步 stdin、有界输出与可选中断回调的子进程。
pub fn run_command(
    mut cmd: Command,
    stdin_data: Option<Vec<u8>>,
    timeout: Duration,
    max_capture_bytes: usize,
    capture_stdio: bool,
    should_interrupt: Option<&dyn Fn() -> Option<String>>,
) -> Result<ProcessOutput, std::io::Error> {
    cmd.stdin(if stdin_data.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    });
    if capture_stdio {
        cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    } else {
        cmd.stdout(Stdio::null()).stderr(Stdio::null());
    }
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }

    let started = Instant::now();
    let mut child = cmd.spawn()?;
    let pgid = child.id() as i32;

    // 独立线程异步写入 stdin 并立即关闭，避免子进程不读 stdin 时父进程死锁。
    if let Some(input) = stdin_data {
        if let Some(mut pipe) = child.stdin.take() {
            thread::spawn(move || {
                let _ = pipe.write_all(&input);
                let _ = pipe.flush();
                drop(pipe);
            });
        }
    }

    let out_rx = if capture_stdio {
        child.stdout.take().map(|pipe| {
            let (tx, rx) = mpsc::sync_channel(1);
            thread::spawn(move || {
                let _ = tx.send(read_tail_bounded(pipe, max_capture_bytes));
            });
            rx
        })
    } else {
        None
    };
    let err_rx = if capture_stdio {
        child.stderr.take().map(|pipe| {
            let (tx, rx) = mpsc::sync_channel(1);
            thread::spawn(move || {
                let _ = tx.send(read_tail_bounded(pipe, max_capture_bytes));
            });
            rx
        })
    } else {
        None
    };

    let deadline = started + timeout.max(Duration::from_millis(50));
    let mut timed_out = false;
    let mut interrupted: Option<String> = None;

    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) => {
                if let Some(check) = should_interrupt {
                    if let Some(reason) = check() {
                        interrupted = Some(reason);
                        unsafe {
                            libc::killpg(pgid, libc::SIGTERM);
                        }
                        let grace_end = Instant::now() + Duration::from_millis(100);
                        let mut exited = None;
                        while Instant::now() < grace_end {
                            if let Ok(Some(st)) = child.try_wait() {
                                exited = Some(st);
                                break;
                            }
                            thread::sleep(Duration::from_millis(10));
                        }
                        if exited.is_none() {
                            unsafe {
                                libc::killpg(pgid, libc::SIGKILL);
                            }
                            let _ = child.kill();
                            exited = child.wait().ok();
                        }
                        break exited;
                    }
                }
                if Instant::now() >= deadline {
                    timed_out = true;
                    unsafe {
                        libc::killpg(pgid, libc::SIGTERM);
                    }
                    let grace_end = Instant::now() + Duration::from_millis(100);
                    let mut exited = None;
                    while Instant::now() < grace_end {
                        if let Ok(Some(st)) = child.try_wait() {
                            exited = Some(st);
                            break;
                        }
                        thread::sleep(Duration::from_millis(10));
                    }
                    if exited.is_none() {
                        unsafe {
                            libc::killpg(pgid, libc::SIGKILL);
                        }
                        let _ = child.kill();
                        exited = child.wait().ok();
                    }
                    break exited;
                }
                thread::sleep(Duration::from_millis(15));
            }
            Err(_) => break None,
        }
    };

    let mut killed_stragglers = false;
    let collect =
        |rx_opt: Option<mpsc::Receiver<(String, bool)>>, killed: &mut bool| -> (String, bool) {
            let Some(rx) = rx_opt else {
                return (String::new(), false);
            };
            match rx.recv_timeout(Duration::from_millis(150)) {
                Ok(pair) => pair,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if !*killed && pgid > 1 {
                        unsafe {
                            libc::killpg(pgid, libc::SIGKILL);
                        }
                        *killed = true;
                    }
                    rx.recv_timeout(Duration::from_millis(100))
                        .unwrap_or_default()
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => (String::new(), false),
            }
        };

    let (stdout, stdout_truncated) = collect(out_rx, &mut killed_stragglers);
    let (stderr, stderr_truncated) = collect(err_rx, &mut killed_stragglers);
    let mut cleanup_unconfirmed = process_group_alive(pgid);
    if cleanup_unconfirmed && (timed_out || interrupted.is_some() || killed_stragglers) {
        cleanup_unconfirmed = kill_process_group(pgid, Duration::from_millis(50));
    }
    let ms = started.elapsed().as_millis() as u64;
    let returncode = if timed_out {
        -9
    } else if interrupted.is_some() {
        -15
    } else {
        status.and_then(|s| s.code()).unwrap_or(-1)
    };
    let ok = !timed_out && interrupted.is_none() && returncode == 0;

    Ok(ProcessOutput {
        ok,
        timed_out,
        interrupted,
        returncode,
        stdout,
        stderr,
        stdout_truncated,
        stderr_truncated,
        ms,
        cleanup_unconfirmed,
    })
}

/// 从管道/子进程 stdout 读取单行 JSON-RPC 消息，施加最大字节上限以防 OOM。
pub fn read_bounded_line<R: std::io::BufRead>(
    reader: &mut R,
    max_bytes: usize,
) -> std::io::Result<Option<String>> {
    let mut buf = Vec::new();
    let mut total = 0usize;
    loop {
        let avail = match reader.fill_buf() {
            Ok(b) => b,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        };
        if avail.is_empty() {
            if buf.is_empty() {
                return Ok(None);
            }
            return Ok(Some(String::from_utf8_lossy(&buf).into_owned()));
        }
        if let Some(pos) = avail.iter().position(|&b| b == b'\n') {
            let take = pos + 1;
            total += take;
            if total > max_bytes {
                reader.consume(take);
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("JSON-RPC line exceeds {max_bytes} bytes"),
                ));
            }
            buf.extend_from_slice(&avail[..pos]);
            reader.consume(take);
            return Ok(Some(String::from_utf8_lossy(&buf).into_owned()));
        }
        let len = avail.len();
        total += len;
        if total > max_bytes {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("JSON-RPC line exceeds {max_bytes} bytes"),
            ));
        }
        buf.extend_from_slice(avail);
        reader.consume(len);
    }
}
