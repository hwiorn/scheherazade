use sch_core::try_acquire_named_lock;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

#[test]
fn a_released_lock_is_not_kept_alive_by_a_concurrent_spawn() {
    let dir = tempfile::tempdir().unwrap();
    let key = dir.path().join("index.db");
    std::fs::write(&key, b"x").unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let spawners: Vec<_> = (0..3)
        .map(|_| {
            let stop = Arc::clone(&stop);
            std::thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    let _ = Command::new("true")
                        .current_dir("/")
                        .stdout(Stdio::null())
                        .status();
                }
            })
        })
        .collect();
    let mut blocked = 0;
    for _ in 0..3000 {
        match try_acquire_named_lock("race", &key).unwrap() {
            Some(lock) => drop(lock),
            None => blocked += 1,
        }
    }
    stop.store(true, Ordering::Relaxed);
    for s in spawners {
        s.join().unwrap();
    }
    assert_eq!(
        blocked, 0,
        "lock was reported held {blocked} times with no holder"
    );
}

#[test]
fn edit_lock_survives_rename_and_temp_directory_isolation() {
    // allium:ConcurrentReadsAndWrites
    if let Some(file) = std::env::var_os("SCH_TEST_EDIT_CHILD") {
        assert!(
            try_acquire_named_lock("edit", std::path::Path::new(&file))
                .unwrap()
                .is_none()
        );
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("lib.rs");
    let next = dir.path().join("next.rs");
    std::fs::write(&file, "fn old() {}").unwrap();
    let guard = sch_core::acquire_named_lock("edit", &file).unwrap();
    std::fs::write(&next, "fn new() {}").unwrap();
    std::fs::rename(next, &file).unwrap();
    let result = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "edit_lock_survives_rename_and_temp_directory_isolation",
        ])
        .env("SCH_TEST_EDIT_CHILD", &file)
        .env("TMPDIR", dir.path())
        .env("TEMP", dir.path())
        .env("TMP", dir.path())
        .status()
        .unwrap();
    assert!(result.success());
    drop(guard);
    assert!(try_acquire_named_lock("edit", &file).unwrap().is_some());
}
