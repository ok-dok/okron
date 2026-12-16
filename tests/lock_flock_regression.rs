use okron::core;
use std::fs;
use tempfile::TempDir;

#[test]
fn flock_acquire_is_exclusive_and_recovers_after_release() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    fs::create_dir_all(&home).unwrap();
    core::set_home_override(Some(home));

    let first = core::acquire_lock("job-locktest", 600.0).expect("first acquire");
    assert!(core::is_locked("job-locktest", 600.0));
    // 同一路径再次获取（同进程或跨进程）必须失败，不能被极小的 stale_s 抢占
    assert!(core::acquire_lock("job-locktest", 600.0).is_none());
    assert!(core::acquire_lock("job-locktest", 0.0).is_none());

    // 释放后必须能重新获取
    core::release_lock(Some(&first));
    assert!(!core::is_locked("job-locktest", 600.0));
    let second = core::acquire_lock("job-locktest", 0.0).expect("re-acquire");
    assert!(core::is_locked("job-locktest", 0.0));
    core::release_lock(Some(&second));
    assert!(!core::is_locked("job-locktest", 600.0));
    core::set_home_override(None);
}
