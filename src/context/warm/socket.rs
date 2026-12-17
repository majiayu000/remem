//! The parent binds first, then passes the listener to the same binary on
//! stdin. No path, request data or key is passed on the command line.
use std::fs::{self, File};
use std::io::{self, BufRead, Read, Write};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::Duration;

use anyhow::{ensure, Context, Result};
use rusqlite::{ffi, Connection};
use sha2::{Digest, Sha256};
use tokio::time::Instant;

use super::{ContextInvocation, Session};
use crate::context::host::HostKind;

const LISTENER: &str = "_REMEM_CONTEXT_LISTENER";
const IDLE: Duration = Duration::from_secs(300);
const SOCKET: &str = ".context.sock";
// The serialized invocation includes a canonical project path in addition
// to the fields from the bounded hook event.
const MAX_REQUEST: usize = 2 * 1024 * 1024;
const IO_TIMEOUT: Duration = Duration::from_secs(12);

pub(crate) fn is_helper() -> bool {
    std::env::var_os(LISTENER).is_some()
}

fn eligible(request: &ContextInvocation) -> bool {
    matches!(request.host, HostKind::CodexCli | HostKind::ClaudeCode)
        && request.session_id.is_some()
        && request.source.is_some()
        && !request.force
        && !request.debug
        && !crate::context::render::helpers::context_debug_enabled()
        && Path::new(&request.cwd).is_absolute()
        && !request
            .source
            .as_deref()
            .is_some_and(|s| s.eq_ignore_ascii_case("clear"))
}

fn private_dir() -> Result<PathBuf> {
    let dir = crate::db::try_data_dir()?;
    let metadata = dir.symlink_metadata()?;
    // SAFETY: geteuid has no arguments or preconditions.
    ensure!(
        dir.is_absolute()
            && metadata.is_dir()
            && metadata.uid() == unsafe { libc::geteuid() }
            && metadata.mode() & 0o077 == 0,
        "context helper needs a private data directory"
    );
    Ok(dir)
}

// A new executable, configuration, store, key or hook environment must use
// a fresh connection. Do not fingerprint database mtime: every audit writes.
fn identity(dir: &Path) -> Result<[u8; 32]> {
    let mut digest = Sha256::new();
    let mut env = std::env::vars_os()
        .filter(|(key, _)| {
            let k = key.as_encoded_bytes();
            k.starts_with(b"REMEM_")
                || k.starts_with(b"GIT_")
                || matches!(k, b"HOME" | b"PATH" | b"XDG_CONFIG_HOME")
        })
        .collect::<Vec<_>>();
    env.sort_unstable();
    for (k, v) in env {
        digest.update(k.as_encoded_bytes());
        digest.update([0]);
        digest.update(v.as_encoded_bytes());
        digest.update([0]);
    }
    let config = crate::runtime_config::config_path()?;
    ensure!(config.is_absolute(), "relative context configuration");
    for path in [std::env::current_exe()?, dir.join(".key"), config] {
        let file = fs::metadata(path)?;
        for v in [
            file.dev(),
            file.ino(),
            file.size(),
            file.ctime() as u64,
            file.ctime_nsec() as u64,
        ] {
            digest.update(v.to_le_bytes());
        }
    }
    let db = fs::metadata(dir.join("remem.db"))?;
    digest.update(db.dev().to_le_bytes());
    digest.update(db.ino().to_le_bytes());
    Ok(digest.finalize().into())
}

fn connect(dir: &Path) -> Result<UnixStream> {
    let path = dir.join(SOCKET);
    match UnixStream::connect(&path) {
        Ok(stream) => return Ok(stream),
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            ) => {}
        Err(e) => return Err(e.into()),
    }
    // Serialize only startup, including the removal of a dead socket.
    let lock = File::open(dir)?;
    fs2::FileExt::lock_exclusive(&lock)?;
    if let Ok(meta) = path.symlink_metadata() {
        ensure!(
            meta.file_type().is_socket(),
            "unexpected file at context socket"
        );
        match UnixStream::connect(&path) {
            Ok(stream) => return Ok(stream),
            Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => fs::remove_file(&path)?,
            Err(e) => return Err(e.into()),
        }
    }
    let listener = UnixListener::bind(&path)?;
    let stream = UnixStream::connect(&path)?;
    Command::new(std::env::current_exe()?)
        .arg("context")
        .env(LISTENER, "1")
        .stdin(Stdio::from(OwnedFd::from(listener)))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()?;
    Ok(stream)
}

// Compact JSON escapes newlines in strings. Frame each message explicitly
// so neither peer needs to wait for the other's socket to close.
fn read_message(reader: impl Read) -> Result<Vec<u8>> {
    let mut line = Vec::new();
    io::BufReader::new(reader).read_until(b'\n', &mut line)?;
    ensure!(
        line.is_empty() || line.ends_with(b"\n"),
        "incomplete or oversized SessionStart message"
    );
    Ok(line)
}

pub(in crate::context) fn dispatch(request: &ContextInvocation) -> Result<Option<String>> {
    if !eligible(request)
        || std::env::var_os("REMEM_CIPHER_KEY").is_some()
        || !crate::retrieval::embedding::provider_configured_off()
    {
        return Ok(None);
    }
    let Ok(dir) = private_dir() else {
        return Ok(None);
    };
    let Ok(expected) = identity(&dir) else {
        return Ok(None);
    };
    let mut bytes = serde_json::to_vec(request)?;
    if bytes.len() > MAX_REQUEST {
        return Ok(None);
    }
    bytes.push(b'\n');
    let mut stream = match connect(&dir) {
        Ok(stream) => stream,
        Err(e) => {
            crate::log::debug(
                "context",
                &format!("running inline, helper unavailable: {e:#}"),
            );
            return Ok(None);
        }
    };
    stream.set_read_timeout(Some(IO_TIMEOUT))?;
    stream.set_write_timeout(Some(IO_TIMEOUT))?;
    let mut ready = [0u8; 32];
    if stream.read_exact(&mut ready).is_err() || ready != expected {
        return Ok(None);
    }
    // Never retry an ambiguous write: the gate may already have emitted.
    stream
        .write_all(&bytes)
        .context("send SessionStart request")?;
    let reply = read_message(stream).context("read SessionStart reply after dispatch")?;
    let response: std::result::Result<String, String> =
        serde_json::from_slice(&reply).context("decode SessionStart reply after dispatch")?;
    response.map(Some).map_err(anyhow::Error::msg)
}

fn handle(stream: &mut UnixStream, session: &mut Session, id: &[u8; 32]) -> Result<bool> {
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(IO_TIMEOUT))?;
    stream.set_write_timeout(Some(IO_TIMEOUT))?;
    stream.write_all(id)?;
    let buf =
        read_message(stream.take(MAX_REQUEST as u64 + 1)).context("read SessionStart request")?;
    if buf.is_empty() {
        return Ok(false);
    }
    let request: ContextInvocation = serde_json::from_slice(&buf)?;
    ensure!(eligible(&request), "unexpected SessionStart request");
    let result = session.render(request).map_err(|err| format!("{err:#}"));
    let mut reply = serde_json::to_vec(&result)?;
    reply.push(b'\n');
    stream
        .write_all(&reply)
        .context("send SessionStart reply")?;
    Ok(result.is_ok())
}

// Each helper process owns one connection. SQLite normally runs a passive
// checkpoint inside the commit that reaches the configured WAL threshold.
// Keep the durable commit on the request path and defer only the checkpoint.
static WAL_FRAMES: AtomicI32 = AtomicI32::new(0);

fn monitor_wal(conn: &Connection) -> Result<i32> {
    unsafe extern "C" fn committed(
        _: *mut std::ffi::c_void,
        _: *mut ffi::sqlite3,
        _: *const std::ffi::c_char,
        frames: i32,
    ) -> i32 {
        WAL_FRAMES.fetch_max(frames, Ordering::Relaxed);
        ffi::SQLITE_OK
    }

    let threshold = conn.query_row("PRAGMA wal_autocheckpoint", [], |row| row.get(0))?;
    if threshold > 0 {
        // SAFETY: the connection is live and exclusively used by this loop.
        // The callback retains no pointers and only updates a static atomic.
        unsafe { ffi::sqlite3_wal_hook(conn.handle(), Some(committed), std::ptr::null_mut()) };
    }
    Ok(threshold)
}

pub(crate) async fn serve() -> Result<()> {
    let listener = UnixListener::from(io::stdin().as_fd().try_clone_to_owned()?);
    listener.set_nonblocking(true)?;
    let listener = tokio::net::UnixListener::from_std(listener)?;
    let dir = private_dir()?;
    let path = dir.join(SOCKET);
    let socket = path.symlink_metadata()?;
    let id = identity(&dir)?;
    let mut session = Session::open()?;
    let threshold = monitor_wal(&session.conn)?;
    let mut checkpoint_at = None;
    #[cfg(target_os = "macos")]
    let mut previous_frames = 0;
    let mut idle_at = Instant::now() + IDLE;
    loop {
        if checkpoint_at.is_some_and(|t| Instant::now() >= t) {
            #[cfg(target_os = "macos")]
            {
                // The first APFS writeback can stall even metadata reads.
                // Keep accepting hooks between bounded WAL growth probes.
                use crate::db::hook_wal::{defer_checkpoint, WAL_SAMPLE_INTERVAL};
                match defer_checkpoint(&session.conn, &mut previous_frames) {
                    Ok(true) => {
                        checkpoint_at = Some(Instant::now() + WAL_SAMPLE_INTERVAL);
                        continue;
                    }
                    Ok(false) => {}
                    Err(e) => crate::log::warn("context", &format!("WAL probe failed: {e:#}")),
                }
                previous_frames = 0;
            }
            checkpoint_at = None;
            if let Err(e) =
                session
                    .conn
                    .query_row("PRAGMA main.wal_checkpoint(PASSIVE)", [], |_| Ok(()))
            {
                crate::log::warn("context", &format!("passive WAL checkpoint failed: {e:#}"));
            }
        }
        let Ok(accepted) =
            tokio::time::timeout_at(checkpoint_at.unwrap_or(idle_at), listener.accept()).await
        else {
            if checkpoint_at.is_some() {
                continue;
            }
            break;
        };
        let (stream, _) = accepted?;
        if private_dir().ok().as_ref() != Some(&dir) || identity(&dir).ok() != Some(id) {
            break;
        }
        match handle(&mut stream.into_std()?, &mut session, &id) {
            Ok(true) => {}
            Ok(false) => break,
            Err(err) => {
                crate::log::error("context", &format!("context helper failed: {err:#}"));
                break;
            }
        }
        let now = Instant::now();
        idle_at = now + IDLE;
        if threshold > 0 && WAL_FRAMES.swap(0, Ordering::Relaxed) >= threshold {
            // Allow an immediate duplicate to finish. Further requests must
            // never push back a scheduled WAL check.
            checkpoint_at.get_or_insert(now + Duration::from_millis(50));
        }
    }
    if path.symlink_metadata().is_ok_and(|m| {
        m.file_type().is_socket() && m.dev() == socket.dev() && m.ino() == socket.ino()
    }) {
        fs::remove_file(path)?;
    }
    Ok(())
}

#[cfg(test)]
#[test]
fn request_and_reply_complete_with_both_sockets_open() -> Result<()> {
    let dir = crate::db::test_support::ScopedTestDataDir::new("context-frame");
    let _db = crate::db::test_support::runtime_connection()?;
    let mut session = Session::open()?;
    let (mut client, mut helper) = UnixStream::pair()?;
    client.set_read_timeout(Some(Duration::from_secs(1)))?;
    let mut request = super::tests::request(&dir);
    request.session_id = Some("two\nlines".into());
    writeln!(client, "{}", serde_json::to_string(&request)?)?;
    assert!(handle(&mut helper, &mut session, &[42; 32])?);
    let mut header = [0; 32];
    client.read_exact(&mut header)?;
    assert_eq!(header, [42; 32]);
    let reply: Result<String, String> = serde_json::from_slice(&read_message(&client)?)?;
    assert!(!reply.unwrap().is_empty());
    assert!(read_message(&b"{}"[..]).is_err());
    assert!(read_message(b"{}\n".as_slice().take(2)).is_err());
    Ok(())
}

#[cfg(test)]
#[test]
fn wal_commit_is_visible_before_the_checkpoint() -> Result<()> {
    let dir = crate::db::test_support::ScopedTestDataDir::new("context-wal");
    fs::create_dir_all(&dir.path)?;
    let path = dir.path.join("wal-test.db");
    let conn = Connection::open(&path)?;
    conn.execute_batch(
        "PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; PRAGMA wal_autocheckpoint=1;",
    )?;
    assert_eq!(monitor_wal(&conn)?, 1);
    conn.execute_batch(
        "CREATE TABLE emitted(id INTEGER PRIMARY KEY); INSERT INTO emitted VALUES (1);",
    )?;
    assert!(WAL_FRAMES.swap(0, Ordering::Relaxed) >= 1);
    let other = Connection::open(path)?;
    assert_eq!(
        other.query_row("SELECT id FROM emitted", [], |row| row.get::<_, i64>(0))?,
        1
    );
    assert_eq!(
        conn.query_row("PRAGMA synchronous", [], |row| row.get::<_, i32>(0))?,
        2
    );
    conn.query_row("PRAGMA main.wal_checkpoint(PASSIVE)", [], |row| {
        assert_eq!(row.get::<_, i32>(0)?, 0);
        assert!(row.get::<_, i32>(2)? > 0);
        Ok(())
    })?;
    Ok(())
}
