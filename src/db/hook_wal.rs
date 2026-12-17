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
const MAX_DEFERRED_FRAMES: i64 = 65_536; // 256 MiB with 4 KiB pages.
#[cfg(target_os = "macos")]
pub(crate) const WAL_SAMPLE_INTERVAL: Duration = Duration::from_millis(750);
#[cfg(target_os = "macos")]
const WAL_QUIET_PERIOD: Duration = Duration::from_secs(10);
const MIN_LAUNCH_INTERVAL: Duration = Duration::from_secs(1);
static CHECKPOINT_REQUESTED: AtomicBool = AtomicBool::new(false);

pub(crate) fn prepare(conn: &Connection) {
    match prepare_inner(conn, crate::runtime_config::hook_runtime_mode()) {
        Ok(true) => CHECKPOINT_REQUESTED.store(true, Ordering::Relaxed),
        Ok(false) => {}
        Err(error) => crate::log::warn("db", &format!("hook WAL maintenance unavailable: {error}")),
    }
}

// Return whether this process should request a checkpoint after the hook.
fn prepare_inner(conn: &Connection, hook: bool) -> Result<bool> {
    conn.set_db_config(SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)?;
    if !hook {
        return Ok(false);
    }
    let pending = pending_frames(conn)?;
    if pending < EARLY_CHECKPOINT_FRAMES {
        return Ok(false);
    }
    #[cfg(target_os = "macos")]
    if pending < MAX_DEFERRED_FRAMES && helper_active()? {
        // Only this connection delegates checkpoints. If the helper dies
        // or stops making progress, a later hook keeps SQLite's default.
        conn.pragma_update(None, "wal_autocheckpoint", 0)?;
        return Ok(false);
    }
    Ok(true)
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

fn pending_frames(conn: &Connection) -> Result<i64> {
    let (frames, written) = conn.query_row("PRAGMA main.wal_checkpoint(NOOP)", [], |row| {
        Ok((row.get::<_, i64>(1)?, row.get::<_, i64>(2)?))
    })?;
    Ok(frames - written)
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
    wait_for_wal_pause(&conn)?;
    conn.execute_batch("PRAGMA main.wal_checkpoint(PASSIVE)")?;
    Ok(())
}

// A first copy-on-write on APFS can block even a concurrent stat of the
// main file. Keep the WAL index alive across a burst without a transaction
// pinning any frames. SQLite can recycle a large WAL without shrinking it,
// so use the current frame count, not file size or time since launch.
#[cfg(target_os = "macos")]
pub(crate) fn defer_checkpoint(
    conn: &Connection,
    last_growth: &mut Option<(i64, std::time::Instant)>,
) -> Result<bool> {
    let pending = pending_frames(conn)?;
    if !(1..MAX_DEFERRED_FRAMES).contains(&pending) {
        return Ok(false);
    }
    // A single unchanged sample can fall between a start and its first
    // prompt. Keep probing for pressure while the helper remains available.
    match *last_growth {
        Some((previous, _)) if pending < previous => Ok(false),
        Some((previous, at)) if pending == previous => Ok(at.elapsed() < WAL_QUIET_PERIOD),
        _ => {
            *last_growth = Some((pending, std::time::Instant::now()));
            Ok(true)
        }
    }
}

#[cfg(target_os = "macos")]
fn wait_for_wal_pause(conn: &Connection) -> Result<()> {
    let mut last_growth = None;
    while defer_checkpoint(conn, &mut last_growth)? {
        std::thread::sleep(WAL_SAMPLE_INTERVAL);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "macos")]
    #[test]
    fn a_hook_crossing_the_old_burst_limit_leaves_writeback_to_the_live_helper() -> Result<()> {
        let dir = crate::db::test_support::ScopedTestDataDir::new_offline("wal-burst");
        let conn = crate::db::open_db()?;
        conn.execute_batch("CREATE TABLE wal_burst (v BLOB); PRAGMA wal_checkpoint(TRUNCATE)")?;
        conn.execute("INSERT INTO wal_burst VALUES (zeroblob(800000))", [])?;
        let pragma = |db: &Connection, name: &str| {
            db.pragma_query_value(None, name, |row| row.get::<_, i64>(0))
        };
        let mut last_growth = None;
        assert!(defer_checkpoint(&conn, &mut last_growth)?);
        let first = last_growth;
        let mut larger = first.map(|(n, at)| (n + 1, at));
        assert!(!defer_checkpoint(&conn, &mut larger)?, "a concurrent flush");
        assert!(defer_checkpoint(&conn, &mut last_growth)?, "short gap");
        assert_eq!(last_growth, first, "a probe cannot extend the quiet period");
        last_growth.as_mut().expect("first sample").1 -= WAL_QUIET_PERIOD;
        assert!(
            !defer_checkpoint(&conn, &mut last_growth)?,
            "an idle WAL must flush"
        );
        let synchronous = pragma(&conn, "synchronous")?;
        assert!(!helper_active()?);
        let guard = lock_options()
            .create_new(true)
            .open(dir.path.join("wal-checkpoint.lock"))?;
        guard.try_lock_exclusive()?;
        assert!(!prepare_inner(&conn, true)?);
        assert_eq!(pragma(&conn, "synchronous")?, synchronous);
        for _ in 0..8 {
            conn.execute("INSERT INTO wal_burst VALUES (zeroblob(8500000))", [])?;
        }
        assert!(
            defer_checkpoint(&conn, &mut last_growth)?,
            "the burst resumed"
        );
        assert!(
            defer_checkpoint(&conn, &mut last_growth)?,
            "growth resets the quiet period"
        );
        let (frames, written) = conn.query_row("PRAGMA wal_checkpoint(NOOP)", [], |row| {
            Ok((row.get::<_, i64>(1)?, row.get::<_, i64>(2)?))
        })?;
        assert!(frames >= 16_384);
        assert_eq!(written, 0, "the hook performed a checkpoint at commit");
        assert_eq!(pragma(&conn, "wal_autocheckpoint")?, 0);
        drop(conn);
        // A helper that exits without checkpointing must not leave a sticky
        // override. The next connection can still drain the committed WAL.
        drop(guard);
        assert!(!helper_active()?);
        let next = crate::db::open_db_without_vector_maintenance()?;
        assert!(prepare_inner(&next, true)?);
        assert_eq!(pragma(&next, "wal_autocheckpoint")?, 1000);
        next.execute("INSERT INTO wal_burst VALUES (NULL)", [])?;
        assert_eq!(pending_frames(&next)?, 0);
        assert!(!prepare_inner(&next, true)?);
        let bytes: i64 =
            next.query_row("SELECT sum(length(v)) FROM wal_burst", [], |r| r.get(0))?;
        assert_eq!(bytes, 68_800_000);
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
        let pending = pending_frames(&conn)?;
        assert!(pending >= EARLY_CHECKPOINT_FRAMES);
        checkpoint()?;
        assert_eq!(pending_frames(&conn)?, pending, "reader pins the WAL");
        reader.execute_batch("COMMIT")?;
        assert_eq!(pending_frames(&conn)?, pending);
        assert_eq!(
            pending_frames(&conn)?,
            pending,
            "probe must leave frames untouched"
        );
        checkpoint()?;
        assert_eq!(pending_frames(&conn)?, 0);
        let size: i64 = reader.query_row("SELECT length(v) FROM wal_fixture", [], |r| r.get(0))?;
        assert_eq!(size, 800000);
        Ok(())
    }
}
