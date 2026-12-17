//! Leave committed frames visible to the next hook without making the last
//! hook to disconnect copy them into the main database on its way out.

use std::fs::OpenOptions;
use std::io::ErrorKind;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use anyhow::Result;
use fs2::FileExt;
use rusqlite::config::DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE;
use rusqlite::Connection;

// Start well before SQLite's normal 1,000-frame automatic checkpoint.
const EARLY_CHECKPOINT_FRAMES: i64 = 128;
#[cfg(target_os = "macos")]
const BURST_CHECKPOINT_FRAMES: i64 = 16_384; // 64 MiB with 4 KiB pages.
const MIN_LAUNCH_INTERVAL: Duration = Duration::from_secs(1);
static CHECKPOINT_REQUESTED: AtomicBool = AtomicBool::new(false);

pub(crate) fn prepare(conn: &Connection) {
    if let Err(error) = prepare_inner(conn, crate::runtime_config::hook_runtime_mode()) {
        crate::log::warn("db", &format!("hook WAL maintenance unavailable: {error}"));
    }
}

fn prepare_inner(conn: &Connection, hook: bool) -> Result<()> {
    conn.set_db_config(SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)?;
    if hook && checkpoint_due(conn)? {
        #[cfg(target_os = "macos")]
        if helper_active()? {
            // Keep the hook that crosses 1,000 frames from undoing the
            // helper's idle wait. This setting is local to this connection.
            conn.pragma_update(None, "wal_autocheckpoint", BURST_CHECKPOINT_FRAMES)?;
            return Ok(());
        }
        CHECKPOINT_REQUESTED.store(true, Ordering::Relaxed);
    }
    Ok(())
}

// A checkpoint can contend with this very hook's reads during copy-on-write.
// Wait for the command to finish and drop its connections before launching.
pub(crate) fn finish() {
    if CHECKPOINT_REQUESTED.swap(false, Ordering::Relaxed) {
        if let Err(error) = launch_checkpoint() {
            crate::log::warn("db", &format!("could not start WAL checkpoint: {error}"));
        }
    }
}

fn lock_options() -> OpenOptions {
    let mut options = OpenOptions::new();
    options.read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    options
}

#[cfg(target_os = "macos")]
fn helper_active() -> Result<bool> {
    let path = super::absolute_data_dir()?.join("wal-checkpoint.lock");
    let lock = match lock_options().open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    match FileExt::try_lock_shared(&lock) {
        Ok(()) => Ok(false),
        Err(error) if error.kind() == ErrorKind::WouldBlock => Ok(true),
        Err(error) => Err(error.into()),
    }
}

fn launch_checkpoint() -> Result<()> {
    let dir = super::absolute_data_dir()?;
    let path = dir.join("wal-checkpoint.lock");
    let mut options = lock_options();
    let (lock, created) = match options.create_new(true).open(&path) {
        Ok(file) => (file, true),
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {
            (options.create_new(false).open(&path)?, false)
        }
        Err(error) => return Err(error.into()),
    };
    match lock.try_lock_exclusive() {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::WouldBlock => return Ok(()),
        Err(error) => return Err(error.into()),
    }
    let metadata = lock.metadata()?;
    anyhow::ensure!(metadata.is_file(), "invalid checkpoint lock file");
    if !created
        && metadata
            .modified()?
            .elapsed()
            .is_ok_and(|age| age < MIN_LAUNCH_INTERVAL)
    {
        return Ok(());
    }
    lock.set_modified(SystemTime::now())?;
    // Pass the lock as unused stdin so the helper owns it until exit. The
    // host must be able to see EOF on both output pipes immediately.
    let _child = Command::new(std::env::current_exe()?)
        .arg("checkpoint-wal")
        .env("REMEM_DATA_DIR", &dir)
        .current_dir(dir)
        .stdin(Stdio::from(lock))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    Ok(())
}

fn checkpoint_due(conn: &Connection) -> Result<bool> {
    let (frames, written) = conn.query_row("PRAGMA main.wal_checkpoint(NOOP)", [], |row| {
        Ok((row.get::<_, i64>(1)?, row.get::<_, i64>(2)?))
    })?;
    Ok(frames - written >= EARLY_CHECKPOINT_FRAMES)
}

pub(crate) fn checkpoint() -> Result<()> {
    let result = checkpoint_inner();
    if let Err(error) = &result {
        crate::log::error("db", &format!("passive WAL checkpoint failed: {error}"));
    }
    result
}

fn checkpoint_inner() -> Result<()> {
    let conn = super::open_db_without_vector_maintenance()?;
    conn.set_db_config(SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)?;
    #[cfg(target_os = "macos")]
    wait_for_wal_pause(&super::try_db_path()?.with_file_name("remem.db-wal"));
    conn.execute_batch("PRAGMA main.wal_checkpoint(PASSIVE)")?;
    Ok(())
}

// A first copy-on-write on APFS can block even a concurrent stat of the
// main file. Keep the WAL index alive across a burst without a transaction
// pinning any frames. Continuous writes cannot extend the deadline.
#[cfg(target_os = "macos")]
fn wait_for_wal_pause(wal: &std::path::Path) {
    const QUIET: Duration = Duration::from_millis(750);
    let start = std::time::Instant::now();
    while let Ok(modified) = wal.symlink_metadata().and_then(|m| m.modified()) {
        let remaining = Duration::from_secs(30).saturating_sub(start.elapsed());
        let delay = QUIET.saturating_sub(modified.elapsed().unwrap_or_default());
        if delay.is_zero() || remaining.is_zero() {
            break;
        }
        std::thread::sleep(delay.min(remaining));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "macos")]
    #[test]
    fn burst_threshold_is_local_to_a_hook_with_a_live_helper() -> Result<()> {
        let dir = crate::db::test_support::ScopedTestDataDir::new_offline("wal-burst");
        let conn = crate::db::open_db()?;
        conn.execute_batch("CREATE TABLE wal_burst (v BLOB); PRAGMA wal_checkpoint(TRUNCATE)")?;
        conn.execute("INSERT INTO wal_burst VALUES (zeroblob(800000))", [])?;
        let pragma = |db: &Connection, name: &str| {
            db.pragma_query_value(None, name, |row| row.get::<_, i64>(0))
        };
        let synchronous = pragma(&conn, "synchronous")?;
        assert!(!helper_active()?);
        let guard = lock_options()
            .create_new(true)
            .open(dir.path.join("wal-checkpoint.lock"))?;
        guard.try_lock_exclusive()?;
        prepare_inner(&conn, true)?;
        assert_eq!(
            pragma(&conn, "wal_autocheckpoint")?,
            BURST_CHECKPOINT_FRAMES
        );
        assert_eq!(pragma(&conn, "synchronous")?, synchronous);
        conn.execute("INSERT INTO wal_burst VALUES (zeroblob(4500000))", [])?;
        assert!(checkpoint_due(&conn)?);
        drop(conn);
        // A helper that exits without checkpointing must not leave a sticky
        // override. The next connection can still drain the committed WAL.
        drop(guard);
        assert!(!helper_active()?);
        let next = crate::db::open_db_without_vector_maintenance()?;
        assert_eq!(pragma(&next, "wal_autocheckpoint")?, 1000);
        next.execute("INSERT INTO wal_burst VALUES (NULL)", [])?;
        assert!(!checkpoint_due(&next)?);
        let bytes: i64 =
            next.query_row("SELECT sum(length(v)) FROM wal_burst", [], |r| r.get(0))?;
        assert_eq!(bytes, 5_300_000);
        Ok(())
    }

    #[test]
    fn probe_does_no_io_back_to_main_and_passive_respects_readers() -> Result<()> {
        let dir = crate::db::test_support::ScopedTestDataDir::new_offline("wal-probe");
        let conn = crate::db::open_db()?;
        conn.execute_batch("CREATE TABLE wal_fixture (v BLOB); PRAGMA wal_checkpoint(TRUNCATE)")?;
        let reader = Connection::open(dir.db_path())?;
        reader.execute_batch("BEGIN; SELECT * FROM wal_fixture")?;
        conn.execute("INSERT INTO wal_fixture VALUES (zeroblob(800000))", [])?;
        assert!(checkpoint_due(&conn)?);
        checkpoint()?;
        assert!(checkpoint_due(&conn)?, "a reader still pins the WAL");
        reader.execute_batch("COMMIT")?;
        assert!(checkpoint_due(&conn)?);
        assert!(
            checkpoint_due(&conn)?,
            "the probe must leave the frames untouched"
        );
        checkpoint()?;
        assert!(!checkpoint_due(&conn)?);
        let size: i64 = reader.query_row("SELECT length(v) FROM wal_fixture", [], |r| r.get(0))?;
        assert_eq!(size, 800000);
        Ok(())
    }
}
