use std::io::Write;
use std::path::Path;
use std::process::Command;

use fs2::FileExt;

use super::config::{
    log_lock_path, log_max_bytes, log_path, log_policy, log_rotation_issue_path, rotated_log_path,
    with_log_dir, without_file_logging, DEFAULT_LOG_LOCK_TIMEOUT_MS, DEFAULT_LOG_MAX_BYTES,
    DEFAULT_LOG_MAX_ROTATED_FILES, MAX_LOG_ROTATED_FILES,
};
use super::test_support::{with_log_envs, with_log_test_data_dir};
use super::write::{rotate_if_needed, LogRotationIssue};
use super::{info, open_log_append};
use crate::db::test_support::ScopedTestDataDir;

fn with_log_env<T>(value: Option<&str>, f: impl FnOnce() -> T) -> T {
    with_log_envs(&[("REMEM_LOG_MAX_BYTES", value)], f)
}

#[test]
fn log_max_bytes_uses_positive_env_override() {
    with_log_env(Some("4096"), || {
        assert_eq!(log_max_bytes(), 4096);
    });
}

#[test]
fn log_max_bytes_rejects_zero_and_invalid() {
    with_log_env(Some("0"), || {
        assert_eq!(log_max_bytes(), DEFAULT_LOG_MAX_BYTES);
    });
    with_log_env(Some("invalid"), || {
        assert_eq!(log_max_bytes(), DEFAULT_LOG_MAX_BYTES);
    });
}

#[test]
fn log_policy_parses_rotation_env_and_collects_invalid_values() {
    with_log_test_data_dir(
        "log-policy-valid",
        &[
            ("REMEM_LOG_MAX_BYTES", Some("4096")),
            ("REMEM_LOG_MAX_ROTATED_FILES", Some("0")),
            ("REMEM_LOG_LOCK_TIMEOUT_MS", Some("50")),
        ],
        |_| {
            let policy = log_policy().expect("log policy should resolve");
            assert_eq!(policy.max_bytes, 4096);
            assert_eq!(policy.max_rotated_files, 0);
            assert_eq!(policy.lock_timeout_ms, 50);
            assert!(policy.invalid_env.is_empty());
        },
    );

    with_log_test_data_dir(
        "log-policy-invalid",
        &[
            ("REMEM_LOG_MAX_BYTES", Some("0")),
            ("REMEM_LOG_MAX_ROTATED_FILES", Some("invalid")),
            ("REMEM_LOG_LOCK_TIMEOUT_MS", Some("0")),
        ],
        |_| {
            let policy = log_policy().expect("log policy should resolve");
            assert_eq!(policy.max_bytes, DEFAULT_LOG_MAX_BYTES);
            assert_eq!(policy.max_rotated_files, DEFAULT_LOG_MAX_ROTATED_FILES);
            assert_eq!(policy.lock_timeout_ms, DEFAULT_LOG_LOCK_TIMEOUT_MS);
            let names = policy
                .invalid_env
                .iter()
                .map(|item| item.name)
                .collect::<Vec<_>>();
            assert_eq!(
                names,
                vec![
                    "REMEM_LOG_MAX_BYTES",
                    "REMEM_LOG_MAX_ROTATED_FILES",
                    "REMEM_LOG_LOCK_TIMEOUT_MS"
                ]
            );
        },
    );

    with_log_test_data_dir(
        "log-policy-huge-retention",
        &[("REMEM_LOG_MAX_ROTATED_FILES", Some("999999999"))],
        |_| {
            let policy = log_policy().expect("log policy should resolve");
            assert_eq!(policy.max_rotated_files, DEFAULT_LOG_MAX_ROTATED_FILES);
            assert_eq!(policy.invalid_env.len(), 1);
            assert_eq!(policy.invalid_env[0].name, "REMEM_LOG_MAX_ROTATED_FILES");
            assert!(policy.invalid_env[0]
                .reason
                .contains(&MAX_LOG_ROTATED_FILES.to_string()));
        },
    );
}

#[test]
fn open_log_append_creates_log_file_in_data_dir() {
    let _data_dir = ScopedTestDataDir::new("log-open-append");

    let file = open_log_append().expect("log file should open");
    drop(file);

    let path = log_path().expect("log path should resolve");
    assert!(path.exists(), "log file should exist at {:?}", path);
}

#[test]
fn open_log_append_rotates_before_returning_handle() {
    let dir = unique_temp_dir("log-open-append-rotates");
    std::fs::create_dir_all(&dir).expect("log dir should create");

    with_log_envs(&[("REMEM_LOG_MAX_BYTES", Some("4"))], || {
        with_log_dir(&dir, || {
            let path = dir.join("remem.log");
            std::fs::write(&path, "oversized").expect("oversized log should write");

            let mut file = open_log_append().expect("log file should open");
            writeln!(file, "child-stderr").expect("child stderr line should write");
            drop(file);

            assert_eq!(
                std::fs::read_to_string(&path).expect("active log should read"),
                "child-stderr\n"
            );
            assert_eq!(
                std::fs::read_to_string(rotated_log_path(&path, 1))
                    .expect("rotated log should read"),
                "oversized"
            );
        });
    });
    std::fs::remove_dir_all(dir).expect("log dir should remove");
}

#[test]
fn with_log_dir_overrides_log_path_for_current_thread() {
    let dir = std::env::temp_dir().join(format!(
        "remem-log-override-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system time before unix epoch")
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).expect("log override dir should create");

    let path = with_log_dir(&dir, || log_path().expect("log path should resolve"));

    assert_eq!(path, dir.join("remem.log"));
    std::fs::remove_dir_all(dir).expect("log override dir should remove");
}

#[test]
fn without_file_logging_keeps_missing_directory_absent() {
    let dir = unique_temp_dir("log-read-only-missing");
    assert!(!dir.exists());
    with_log_dir(&dir, || {
        without_file_logging(|| {
            super::error("doctor", "visible-error-without-file-write");
            super::warn("doctor", "visible-warning-without-file-write");
            assert!(open_log_append().is_none());
            let health = super::log_health_snapshot().expect("log health should remain available");
            assert_eq!(health.path, dir.join("remem.log"));
            assert_eq!(health.active_bytes, 0);
        });
        assert!(
            !dir.exists(),
            "read-only logging must not create the data directory"
        );
        info("log-scope", "ordinary-logging-restored");
    });
    let log = std::fs::read_to_string(dir.join("remem.log")).expect("ordinary log should exist");
    assert!(log.contains("ordinary-logging-restored"));
    assert!(!log.contains("without-file-write"));
    std::fs::remove_dir_all(dir).expect("log directory should remove");
}

#[test]
fn without_file_logging_preserves_existing_files() {
    let dir = unique_temp_dir("log-read-only-existing");
    std::fs::create_dir_all(&dir).expect("fixture directory should create");
    let path = dir.join("remem.log");
    for (file, contents) in [
        (path.clone(), "active-log-sentinel"),
        (rotated_log_path(&path, 1), "retained-log-sentinel"),
        (rotated_log_path(&path, 2), "above-retention-sentinel"),
        (log_lock_path(&path), "lock-sentinel"),
    ] {
        std::fs::write(file, contents).expect("fixture file should write");
    }
    write_issue(
        &log_rotation_issue_path(&path),
        &LogRotationIssue {
            kind: "lock_timeout".to_string(),
            message: "existing issue".to_string(),
            path: path.display().to_string(),
            at_epoch: 1,
        },
    );
    let before: Vec<_> = std::fs::read_dir(&dir)
        .expect("fixture should list")
        .map(|entry| {
            let path = entry.expect("fixture entry should read").path();
            let bytes = std::fs::read(&path).expect("fixture bytes should read");
            (path, bytes)
        })
        .collect();
    with_log_envs(
        &[
            ("REMEM_LOG_MAX_BYTES", Some("1")),
            ("REMEM_LOG_MAX_ROTATED_FILES", Some("1")),
        ],
        || {
            with_log_dir(&dir, || {
                without_file_logging(|| {
                    info("doctor", "must-not-append-or-rotate");
                    assert!(open_log_append().is_none());
                    let health =
                        super::log_health_snapshot().expect("existing log health should read");
                    assert_eq!(health.path, path);
                    assert_eq!(health.active_bytes, b"active-log-sentinel".len() as u64);
                    assert_eq!(
                        health
                            .issue
                            .expect("existing issue should remain visible")
                            .message,
                        "existing issue"
                    );
                })
            });
        },
    );
    assert_eq!(
        std::fs::read_dir(&dir)
            .expect("fixture should list")
            .count(),
        before.len()
    );
    for (path, bytes) in before {
        assert_eq!(
            std::fs::read(path).expect("fixture bytes should remain readable"),
            bytes
        );
    }
    std::fs::remove_dir_all(dir).expect("fixture directory should remove");
}

#[test]
fn without_file_logging_restores_after_nested_error_and_unwind() {
    let dir = unique_temp_dir("log-read-only-restoration");
    with_log_envs(&[("REMEM_LOG_MAX_BYTES", Some("10485760"))], || {
        with_log_dir(&dir, || {
            let result: Result<(), &str> = without_file_logging(|| {
                without_file_logging(|| info("doctor", "inner-scope"));
                info("doctor", "outer-scope-after-inner-return");
                assert!(open_log_append().is_none());
                assert!(!dir.exists());
                Err("expected error")
            });
            assert_eq!(result, Err("expected error"));
            info("log-scope", "after-error");
            let path = dir.join("remem.log");
            let before = std::fs::read(&path).expect("logging should resume after an error result");
            let unwind = std::panic::catch_unwind(|| {
                without_file_logging(|| {
                    info("doctor", "must-not-write-before-panic");
                    panic!("expected scope unwind");
                })
            });
            assert!(unwind.is_err());
            assert_eq!(
                std::fs::read(&path).expect("existing log should read"),
                before
            );
            info("log-scope", "after-unwind");
            let log = std::fs::read_to_string(path).expect("logging should resume after unwinding");
            assert!(log.contains("after-error"));
            assert!(log.contains("after-unwind"));
            assert!(!log.contains("must-not-write-before-panic"));
        });
    });
    std::fs::remove_dir_all(dir).expect("fixture directory should remove");
}

#[test]
fn without_file_logging_is_confined_to_current_thread() {
    let root = unique_temp_dir("log-read-only-thread");
    let parent = root.join("suppressed");
    let other = root.join("other-thread");
    with_log_dir(&parent, || {
        without_file_logging(|| {
            let other = other.clone();
            std::thread::spawn(move || {
                with_log_dir(&other, || info("log-scope", "other-thread-write"))
            })
            .join()
            .expect("independent writer should finish");
            info("doctor", "current-thread-suppressed");
            assert!(open_log_append().is_none());
        })
    });
    assert!(!parent.exists());
    assert!(std::fs::read_to_string(other.join("remem.log"))
        .expect("other thread should keep normal logging")
        .contains("other-thread-write"));
    std::fs::remove_dir_all(root).expect("fixture directory should remove");
}

#[test]
fn rotate_if_needed_shifts_existing_files() {
    let data_dir = ScopedTestDataDir::new("log-rotate");
    // Use a dedicated test path — NOT the real log path — so concurrent
    // tests' log writes (e.g. migration auto-upgrade) cannot contaminate
    // the file we are about to rotate.
    let path = data_dir.path.join("logs").join("rotate-test.log");
    let parent = path.parent().expect("log file should have parent");
    std::fs::create_dir_all(parent).expect("log dir should create");

    std::fs::write(&path, "base-payload").expect("base log should write");
    std::fs::write(format!("{}.1", path.display()), "older-1").expect("log.1 should write");
    std::fs::write(format!("{}.2", path.display()), "older-2").expect("log.2 should write");
    std::fs::write(format!("{}.3", path.display()), "older-3").expect("log.3 should write");

    rotate_if_needed(&path, 4, DEFAULT_LOG_MAX_ROTATED_FILES).expect("rotation should succeed");

    assert!(
        !path.exists(),
        "base log should be renamed away during rotation"
    );
    assert_eq!(
        std::fs::read_to_string(format!("{}.1", path.display())).expect("log.1 should read"),
        "base-payload"
    );
    assert_eq!(
        std::fs::read_to_string(format!("{}.2", path.display())).expect("log.2 should read"),
        "older-1"
    );
    assert_eq!(
        std::fs::read_to_string(format!("{}.3", path.display())).expect("log.3 should read"),
        "older-2"
    );
}

#[test]
fn rotate_if_needed_honors_configured_retention() {
    let data_dir = ScopedTestDataDir::new("log-rotate-retention");
    let path = data_dir.path.join("logs").join("rotate-retention.log");
    std::fs::create_dir_all(path.parent().expect("log file should have parent"))
        .expect("log dir should create");

    std::fs::write(&path, "active").expect("active log should write");
    for index in 1..=6 {
        std::fs::write(rotated_log_path(&path, index), format!("older-{index}"))
            .expect("rotated log should write");
    }

    rotate_if_needed(&path, 1, 5).expect("rotation should succeed");

    assert_eq!(
        std::fs::read_to_string(rotated_log_path(&path, 1)).expect("log.1 should read"),
        "active"
    );
    assert_eq!(
        std::fs::read_to_string(rotated_log_path(&path, 5)).expect("log.5 should read"),
        "older-4"
    );
    assert!(
        !rotated_log_path(&path, 6).exists(),
        "suffix above configured retention should be removed"
    );
}

#[test]
fn rotate_if_needed_reduced_retention_cleans_stale_suffixes_before_size_check() {
    let data_dir = ScopedTestDataDir::new("log-rotate-reduced-retention");
    let path = data_dir.path.join("logs").join("rotate-reduced.log");
    std::fs::create_dir_all(path.parent().expect("log file should have parent"))
        .expect("log dir should create");

    std::fs::write(&path, "tiny").expect("active log should write");
    std::fs::write(rotated_log_path(&path, 4), "stale-4").expect("log.4 should write");
    std::fs::write(rotated_log_path(&path, 5), "stale-5").expect("log.5 should write");

    rotate_if_needed(&path, 9999, 3).expect("rotation should succeed");

    assert_eq!(
        std::fs::read_to_string(&path).expect("active log should read"),
        "tiny"
    );
    assert!(!rotated_log_path(&path, 4).exists());
    assert!(!rotated_log_path(&path, 5).exists());
}

#[test]
fn reduced_retention_cleans_sparse_rotations_but_leaves_unowned_names() {
    let data_dir = ScopedTestDataDir::new("log-rotate-sparse");
    std::fs::create_dir_all(&data_dir.path).expect("log directory should exist");
    let path = data_dir.path.join("remem.log");
    let last = rotated_log_path(&path, MAX_LOG_ROTATED_FILES);
    let unrelated = [
        rotated_log_path(&path, MAX_LOG_ROTATED_FILES + 1),
        path.with_file_name("remem.log.004"),
        path.with_file_name("summary-hook-spill.replay-1-2-3.failed.lock"),
    ];
    for file in &unrelated {
        std::fs::write(file, "keep").expect("unrelated file should write");
    }
    for num_files in [0, MAX_LOG_ROTATED_FILES + 1] {
        for i in 0..num_files {
            std::fs::write(data_dir.path.join(format!("spill-{i}.lock")), b"")
                .expect("spill fixture");
        }
        std::fs::write(&last, "stale").expect("sparse log should write");
        let health = super::log_health_snapshot().expect("log health should read");
        assert_eq!(health.total_bytes, 5);

        rotate_if_needed(&path, 9999, 3).expect("rotation should succeed");

        assert!(!last.exists());
        for file in &unrelated {
            assert_eq!(
                std::fs::read_to_string(file).expect("unrelated file"),
                "keep"
            );
        }
    }
}

#[test]
fn rotate_if_needed_zero_retention_removes_active_and_suffixes() {
    let data_dir = ScopedTestDataDir::new("log-rotate-zero-retention");
    let path = data_dir.path.join("logs").join("rotate-zero.log");
    std::fs::create_dir_all(path.parent().expect("log file should have parent"))
        .expect("log dir should create");

    std::fs::write(&path, "active").expect("active log should write");
    std::fs::write(rotated_log_path(&path, 1), "older-1").expect("log.1 should write");
    std::fs::write(rotated_log_path(&path, 2), "older-2").expect("log.2 should write");

    rotate_if_needed(&path, 1, 0).expect("rotation should succeed");

    assert!(!path.exists(), "active log should be removed");
    assert!(!rotated_log_path(&path, 1).exists());
    assert!(!rotated_log_path(&path, 2).exists());
}

#[test]
fn write_log_lock_timeout_preserves_line_and_records_issue() {
    with_log_test_data_dir(
        "log-lock-timeout",
        &[
            ("REMEM_LOG_LOCK_TIMEOUT_MS", Some("1")),
            ("REMEM_STDERR_TO_LOG", Some("1")),
        ],
        |_| {
            let path = log_path().expect("log path should resolve");
            let lock_path = log_lock_path(&path);
            std::fs::create_dir_all(lock_path.parent().expect("lock should have parent"))
                .expect("lock parent should create");
            let lock_file = std::fs::OpenOptions::new()
                .create(true)
                .read(true)
                .write(true)
                .truncate(false)
                .open(&lock_path)
                .expect("lock file should open");
            lock_file
                .lock_exclusive()
                .expect("lock file should lock for test");

            info("log-timeout-test", "preserved-timeout-line");

            lock_file.unlock().expect("lock file should unlock");
            assert!(
                std::fs::read_to_string(&path)
                    .expect("active log should read")
                    .contains("preserved-timeout-line"),
                "fallback should preserve log line"
            );
            let issue = read_issue(&log_rotation_issue_path(&path));
            assert_eq!(issue.kind, "lock_timeout");
        },
    );
}

#[test]
fn write_log_lock_open_failure_preserves_line_and_records_issue() {
    with_log_test_data_dir(
        "log-lock-open-failure",
        &[("REMEM_STDERR_TO_LOG", Some("1"))],
        |data_dir| {
            let log_dir = data_dir.path.join("lock-open-failure-log-dir");
            std::fs::create_dir_all(&log_dir).expect("log dir should create");
            with_log_dir(&log_dir, || {
                let path = log_path().expect("log path should resolve");
                let lock_path = log_lock_path(&path);
                std::fs::create_dir_all(&lock_path).expect("lock path directory should create");

                info("log-lock-open-failure-test", "preserved-lock-open-line");

                assert!(
                    std::fs::read_to_string(&path)
                        .expect("active log should read")
                        .contains("preserved-lock-open-line"),
                    "fallback should preserve log line when lock file cannot open"
                );
                let issue = read_issue(&log_rotation_issue_path(&path));
                assert_eq!(issue.kind, "lock_open_failed");
            });
        },
    );
}

#[test]
fn write_log_rotate_failure_preserves_line_and_records_issue() {
    with_log_test_data_dir(
        "log-rotate-failure",
        &[
            ("REMEM_LOG_MAX_BYTES", Some("1")),
            ("REMEM_LOG_MAX_ROTATED_FILES", Some("1")),
            ("REMEM_STDERR_TO_LOG", Some("1")),
        ],
        |_| {
            let path = log_path().expect("log path should resolve");
            std::fs::create_dir_all(path.parent().expect("log should have parent"))
                .expect("log parent should create");
            std::fs::write(&path, "oversized").expect("active log should write");
            std::fs::create_dir(rotated_log_path(&path, 1)).expect("blocking dir should create");

            info("log-rotate-failure-test", "preserved-rotate-line");

            assert!(
                std::fs::read_to_string(&path)
                    .expect("active log should read")
                    .contains("preserved-rotate-line"),
                "fallback should preserve log line"
            );
            let issue = read_issue(&log_rotation_issue_path(&path));
            assert_eq!(issue.kind, "rotate_failed");
        },
    );
}

#[test]
fn successful_prepare_does_not_clear_newer_same_second_issue() {
    with_log_test_data_dir(
        "log-sidecar-newer-same-second",
        &[("REMEM_STDERR_TO_LOG", Some("1"))],
        |_| {
            let path = log_path().expect("log path should resolve");
            std::fs::create_dir_all(path.parent().expect("log should have parent"))
                .expect("log parent should create");
            let sidecar = log_rotation_issue_path(&path);
            write_issue(
                &sidecar,
                &LogRotationIssue {
                    kind: "lock_timeout".to_string(),
                    message: "same-second issue".to_string(),
                    path: path.display().to_string(),
                    at_epoch: chrono::Utc::now().timestamp(),
                },
            );

            info("log-sidecar-test", "healthy-line");

            assert!(
                sidecar.exists(),
                "same-second issue must not be cleared by a successful writer"
            );
        },
    );
}

#[cfg(unix)]
#[test]
fn log_files_are_created_private_on_unix() {
    use std::os::unix::fs::PermissionsExt;

    with_log_test_data_dir(
        "log-permissions",
        &[
            ("REMEM_LOG_MAX_BYTES", Some("1")),
            ("REMEM_LOG_MAX_ROTATED_FILES", Some("1")),
            ("REMEM_STDERR_TO_LOG", Some("1")),
        ],
        |_| {
            info("log-permission-test", "first-line");
            info("log-permission-test", "second-line");

            let path = log_path().expect("log path should resolve");
            assert_eq!(mode(&path), 0o600, "active log mode");
            assert_eq!(mode(&rotated_log_path(&path, 1)), 0o600, "rotated log mode");
            assert_eq!(mode(&log_lock_path(&path)), 0o600, "lock file mode");

            std::fs::remove_file(rotated_log_path(&path, 1)).expect("rotated log should remove");
            std::fs::create_dir(rotated_log_path(&path, 1)).expect("blocking dir should create");
            info("log-permission-test", "diagnostic-line");
            assert_eq!(
                mode(&log_rotation_issue_path(&path)),
                0o600,
                "diagnostic sidecar mode"
            );
        },
    );

    fn mode(path: &Path) -> u32 {
        std::fs::metadata(path)
            .expect("path should have metadata")
            .permissions()
            .mode()
            & 0o777
    }
}

#[test]
fn subprocess_writers_preserve_lines_and_retention() {
    let data_dir = unique_temp_dir("log-subprocess-writers");
    std::fs::create_dir_all(&data_dir).expect("subprocess log dir should create");
    let exe = std::env::current_exe().expect("test binary should resolve");
    let workers = 4;
    let lines_per_worker = 6;
    let max_rotated_files = 20;

    let mut children = Vec::new();
    for worker in 0..workers {
        let prefix = format!("worker-{worker}");
        let child = Command::new(&exe)
            .arg("--exact")
            .arg("log::tests::subprocess_log_writer_helper")
            .arg("--ignored")
            .arg("--nocapture")
            .env("REMEM_LOG_SUBPROCESS_WRITER", "1")
            .env("REMEM_LOG_SUBPROCESS_PREFIX", &prefix)
            .env("REMEM_LOG_SUBPROCESS_LINES", lines_per_worker.to_string())
            .env("REMEM_DATA_DIR", &data_dir)
            .env("REMEM_ALLOW_PLAINTEXT_DB", "1")
            .env("REMEM_LOG_MAX_BYTES", "256")
            .env("REMEM_LOG_MAX_ROTATED_FILES", max_rotated_files.to_string())
            .env("REMEM_LOG_LOCK_TIMEOUT_MS", "1000")
            .env("REMEM_STDERR_TO_LOG", "1")
            .spawn()
            .expect("child log writer should spawn");
        children.push((prefix, child));
    }

    for (prefix, mut child) in children {
        let status = child.wait().expect("child log writer should wait");
        assert!(status.success(), "child {prefix} should succeed: {status}");
    }

    let path = data_dir.join("remem.log");
    let combined = read_all_log_text(&path, max_rotated_files);
    for worker in 0..workers {
        for line in 0..lines_per_worker {
            let needle = format!("worker-{worker}-{line}");
            assert!(
                combined.contains(&needle),
                "combined logs should contain {needle}; got {combined:?}"
            );
        }
    }
    assert_no_suffix_above(&path, max_rotated_files);
    std::fs::remove_dir_all(&data_dir).expect("subprocess log dir should remove");
}

#[test]
#[ignore]
fn subprocess_log_writer_helper() {
    if std::env::var("REMEM_LOG_SUBPROCESS_WRITER").as_deref() != Ok("1") {
        return;
    }
    let prefix = std::env::var("REMEM_LOG_SUBPROCESS_PREFIX").expect("prefix should be set");
    let lines = std::env::var("REMEM_LOG_SUBPROCESS_LINES")
        .expect("line count should be set")
        .parse::<usize>()
        .expect("line count should parse");
    for index in 0..lines {
        info("log-subprocess-writer", &format!("{prefix}-{index}"));
    }
}

fn read_issue(path: &Path) -> LogRotationIssue {
    let bytes = std::fs::read(path).expect("issue sidecar should read");
    serde_json::from_slice(&bytes).expect("issue sidecar should parse")
}

fn write_issue(path: &Path, issue: &LogRotationIssue) {
    let bytes = serde_json::to_vec(issue).expect("issue should serialize");
    std::fs::write(path, bytes).expect("issue sidecar should write");
}

fn read_all_log_text(path: &Path, max_rotated_files: usize) -> String {
    let mut text = std::fs::read_to_string(path).unwrap_or_default();
    for index in 1..=max_rotated_files {
        text.push_str(&std::fs::read_to_string(rotated_log_path(path, index)).unwrap_or_default());
    }
    text
}

fn assert_no_suffix_above(path: &Path, max_rotated_files: usize) {
    let Some(parent) = path.parent() else {
        return;
    };
    let Some(base_name) = path.file_name().and_then(|name| name.to_str()) else {
        return;
    };
    let prefix = format!("{base_name}.");
    for entry in std::fs::read_dir(parent).expect("log dir should read") {
        let entry = entry.expect("log dir entry should read");
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(suffix) = name.strip_prefix(&prefix) else {
            continue;
        };
        let Ok(index) = suffix.parse::<usize>() else {
            continue;
        };
        assert!(
            index <= max_rotated_files,
            "suffix {index} should not exceed retention {max_rotated_files}"
        );
    }
}

fn unique_temp_dir(label: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "remem-test-{}-{}-{}",
        label,
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system time before unix epoch")
            .as_nanos()
    ))
}
