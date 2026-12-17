//! Cross-process SessionStart checks against the real SQLCipher build.

use std::io::Write;
use std::process::{Command, Stdio};

#[test]
fn session_start_survives_reopen_and_bad_advisory_data() -> anyhow::Result<()> {
    let dir = std::env::temp_dir().join(format!(
        "remem-hook-wal-{}-{}",
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap()
    ));
    std::fs::create_dir(&dir)?;
    let key = "ab".repeat(32);
    let full = env!("CARGO_BIN_EXE_remem");
    let slim = env!("CARGO_BIN_EXE_remem-hook");
    let command = |exe: &str| {
        let mut cmd = Command::new(exe);
        cmd.current_dir(&dir)
            .env("HOME", &dir)
            .env("REMEM_DATA_DIR", &dir)
            .env("REMEM_CONFIG", dir.join("config.toml"))
            .env("REMEM_CIPHER_KEY", format!("v2:{key}"))
            .env("REMEM_EMBEDDINGS_PROVIDER", "feature-hash")
            .env_remove("REMEM_ALLOW_PLAINTEXT_DB")
            .env_remove("REMEM_DISABLE_HOOKS");
        cmd
    };
    let init = command(full)
        .args(["usage", "--days", "1", "--weeks", "1"])
        .output()?;
    assert!(
        init.status.success(),
        "{}",
        String::from_utf8_lossy(&init.stderr)
    );
    for (index, binary) in [full, slim].into_iter().enumerate() {
        let session = format!("encrypted-session-{index}");
        let payload = serde_json::json!({"cwd":dir,"session_id":session,"source":"startup"});
        let mut child = command(binary)
            .args(["context", "--host", "codex-cli", "--gate", "strict"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.to_string().as_bytes())?;
        let output = child.wait_with_output()?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(dir.join("remem.db-wal").metadata()?.len() > 32);
        // Back up before reopening the main file. A normal SQLite close is
        // allowed to checkpoint, which would hide a WAL-blind backup.
        let backup = dir.join(format!("snapshot-{index}.db"));
        let saved = command(full)
            .args(["admin", "backup", "--output"])
            .arg(&backup)
            .output()?;
        assert!(
            saved.status.success(),
            "{}",
            String::from_utf8_lossy(&saved.stderr)
        );
        let restored = rusqlite::Connection::open(&backup)?;
        assert!(restored
            .execute_batch("SELECT * FROM sqlite_schema")
            .is_err());
        drop(restored);
        let restored = rusqlite::Connection::open(&backup)?;
        restored.execute_batch(&format!("PRAGMA key = \"x'{key}'\";"))?;
        let saved_version: String = restored.query_row(
            "SELECT data_version FROM context_injections WHERE session_id = ?1",
            [&session],
            |row| row.get(0),
        )?;
        let maintenance = command(binary).arg("checkpoint-wal").output()?;
        assert!(
            maintenance.status.success(),
            "{}",
            String::from_utf8_lossy(&maintenance.stderr)
        );
        assert!(maintenance.stdout.is_empty());
        let db = rusqlite::Connection::open(dir.join("remem.db"))?;
        db.execute_batch(&format!("PRAGMA key = \"x'{key}'\";"))?;
        let version: String = db.query_row(
            "SELECT data_version FROM context_injections WHERE session_id = ?1",
            [session],
            |row| row.get(0),
        )?;
        assert!(version.starts_with("v3:"));
        assert_eq!(version, saved_version);
        #[cfg(target_os = "macos")]
        {
            let hint = std::fs::read_dir(&dir)?
                .filter_map(Result::ok)
                .find(|e| {
                    e.file_name()
                        .to_string_lossy()
                        .starts_with("context-pages-")
                })
                .expect("the full and slim processes must both record their reads");
            let contents = std::fs::read_to_string(hint.path())?;
            let envelope: serde_json::Value = serde_json::from_str(&contents)?;
            assert_eq!(envelope["protected"], "remem-spill-v1");
            assert!(!contents.contains("blocks"));
            if index == 0 {
                std::fs::write(hint.path(), b"corrupt")?;
            }
        }
    }
    std::fs::remove_dir_all(dir)?;
    Ok(())
}
