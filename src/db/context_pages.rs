//! macOS SessionStart read-ahead. This process still reads every page through
//! SQLCipher. The only information retained is a bounded set of file offsets.

use std::cell::RefCell;
use std::collections::HashSet;
use std::fs::File;
use std::io::{ErrorKind, Read};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use anyhow::Result;
use rusqlite::{ffi, Connection};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const DB_PAGE: u32 = 4096;
const BLOCK: u32 = 16 * 1024;
const MAX_BLOCKS: usize = 6144; // 96 MiB of advisory ranges per start.
const MAX_HINT_BYTES: u64 = 160 * 1024;
const ADVISE_BUDGET: Duration = Duration::from_millis(50);

type Fetch =
    unsafe extern "C" fn(*mut ffi::sqlite3_pcache, u32, i32) -> *mut ffi::sqlite3_pcache_page;
static SQLITE_FETCH: OnceLock<Fetch> = OnceLock::new();
thread_local! {
    static READS: RefCell<Option<HashSet<u32>>> = const { RefCell::new(None) };
}

/// Observe page numbers in a dedicated context process. SQLite continues to
/// own all cache allocations, lookups, eviction and page data.
///
/// # Safety
/// Call only from main before starting other threads or using SQLite.
pub unsafe fn install() {
    let mut methods = std::mem::MaybeUninit::<ffi::sqlite3_pcache_methods2>::uninit();
    // SAFETY: GETPCACHE2 fills the supplied method table on success.
    if unsafe { ffi::sqlite3_config(ffi::SQLITE_CONFIG_GETPCACHE2, methods.as_mut_ptr()) }
        != ffi::SQLITE_OK
    {
        return;
    }
    let mut methods = unsafe { methods.assume_init() };
    let Some(fetch) = methods.xFetch else { return };
    if SQLITE_FETCH.set(fetch).is_err() {
        return;
    }
    methods.xFetch = Some(observe_fetch);
    // SAFETY: PCACHE2 copies the table. Both function pointers live until exit.
    unsafe { ffi::sqlite3_config(ffi::SQLITE_CONFIG_PCACHE2, &mut methods as *mut _) };
}

unsafe extern "C" fn observe_fetch(
    cache: *mut ffi::sqlite3_pcache,
    page: u32,
    create: i32,
) -> *mut ffi::sqlite3_pcache_page {
    let Some(fetch) = SQLITE_FETCH.get() else {
        return std::ptr::null_mut();
    };
    // SAFETY: forward SQLite's exact arguments once, returning its result unchanged.
    let result = unsafe { fetch(cache, page, create) };
    if !result.is_null() && page != 0 && create != 0 {
        let _ = READS.try_with(|cell| {
            if let Ok(mut reads) = cell.try_borrow_mut() {
                if let Some(set) = reads.as_mut() {
                    if set.len() < MAX_BLOCKS {
                        set.insert((page - 1) / (BLOCK / DB_PAGE));
                    }
                }
            }
        });
    }
    result
}

#[derive(Serialize, Deserialize)]
struct Hint {
    project: [u8; 32],
    blocks: Vec<u32>,
}

pub(crate) struct Recording {
    path: PathBuf,
    hint: Hint,
}

pub(crate) fn begin(project: &str) -> Option<Recording> {
    SQLITE_FETCH.get()?;
    // A context process owns one database. Closing an advisory descriptor
    // while SQLite is live can release its POSIX locks, even on a different
    // descriptor. Keep at most one file open until this process exits.
    static ADVISORY: OnceLock<Option<Arc<File>>> = OnceLock::new();
    begin_first(project, &ADVISORY)
}

fn begin_first(project: &str, advisory: &OnceLock<Option<Arc<File>>>) -> Option<Recording> {
    // A warm connection only fetches missing pages. Do not overwrite a
    // cold-start hint with this partial working set.
    if advisory.get().is_some() {
        return None;
    }
    let db = super::try_db_path().ok()?;
    let project: [u8; 32] = Sha256::digest(project).into();
    // Bound disk usage even when the user switches between thousands of trees.
    let path = db.with_file_name(format!("context-pages-{:02x}", project[0] % 64));
    let blocks = match read_hint(&path, project) {
        Ok(blocks) => blocks,
        Err(error) => {
            crate::log::warn("context", &format!("ignoring read-ahead hint: {error}"));
            Vec::new()
        }
    };
    advisory.get_or_init(|| {
        if blocks.is_empty() {
            None
        } else {
            advise(&db, &blocks)
                .inspect_err(|error| {
                    crate::log::warn("context", &format!("read-ahead unavailable: {error}"));
                })
                .ok()
        }
    });
    READS.set(Some(HashSet::with_capacity(MAX_BLOCKS)));
    Some(Recording {
        path,
        hint: Hint { project, blocks },
    })
}

impl Recording {
    pub(crate) fn record(&mut self, conn: &Connection) {
        // SQLCipher returns a textual page size and plain SQLite an integer.
        let size = conn.query_row(
            "SELECT CAST(page_size AS INTEGER) FROM pragma_page_size",
            [],
            |row| row.get::<_, u32>(0),
        );
        if !matches!(size, Ok(DB_PAGE)) {
            return;
        }
        let Some(set) = READS.take() else { return };
        if set.is_empty() || still_representative(&self.hint.blocks, &set) {
            return;
        }
        self.hint.blocks = set.into_iter().collect();
        self.hint.blocks.sort_unstable();
        if let Err(error) = self.save() {
            crate::log::warn(
                "context",
                &format!("could not save read-ahead hint: {error}"),
            );
        }
    }

    fn save(&self) -> Result<()> {
        anyhow::ensure!(!self.path.is_symlink(), "read hint is a symlink");
        let payload = super::spill_crypto::encode_json_line(&self.hint)?;
        crate::atomic_file::replace_read_hint(&self.path, payload.as_bytes())
    }
}

// Compare with the last saved sample, so incremental drift accumulates.
// A single random audit insert should not force a sync in every session.
fn still_representative(previous: &[u32], current: &HashSet<u32>) -> bool {
    let longest = previous.len().max(current.len());
    let required = longest - longest / 100;
    previous.len().min(current.len()) >= required
        && previous.iter().filter(|b| current.contains(*b)).count() >= required
}

impl Drop for Recording {
    fn drop(&mut self) {
        READS.take();
    }
}

// Both SQLite connections see the same database file, but xFetch runs on
// the calling thread. Join the samples once instead of locking every fetch.
pub(crate) fn collect_reader<T>(read: impl FnOnce() -> T) -> (T, HashSet<u32>) {
    READS.set(Some(HashSet::with_capacity(MAX_BLOCKS)));
    (read(), READS.take().unwrap_or_default())
}

pub(crate) fn include_reader(blocks: HashSet<u32>) {
    READS.with(|cell| {
        if let Some(set) = cell.borrow_mut().as_mut() {
            for block in blocks {
                if set.len() == MAX_BLOCKS {
                    break;
                }
                set.insert(block);
            }
        }
    });
}

fn read_hint(path: &Path, project: [u8; 32]) -> Result<Vec<u32>> {
    let mut data = String::new();
    let file = match File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    anyhow::ensure!(file.metadata()?.is_file(), "invalid read hint");
    file.take(MAX_HINT_BYTES).read_to_string(&mut data)?;
    let hint: Hint = super::spill_crypto::decode_json_line(&data)?;
    if hint.project != project
        || hint.blocks.len() > MAX_BLOCKS
        || !hint.blocks.windows(2).all(|pair| pair[0] < pair[1])
    {
        return Ok(Vec::new());
    }
    Ok(hint.blocks)
}

fn advise(path: &Path, blocks: &[u32]) -> Result<Arc<File>> {
    let file = File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let metadata = file.metadata()?;
    anyhow::ensure!(metadata.is_file(), "expected a regular database file");
    let size = metadata.len();
    let file = Arc::new(file);
    let deadline = Instant::now() + ADVISE_BUDGET;
    for batch in blocks.chunks(blocks.len().div_ceil(8)) {
        let reader = Arc::clone(&file);
        let batch = batch.to_vec();
        let launch = std::thread::Builder::new().spawn(move || {
            for run in batch.chunk_by(|a, b| a.checked_add(1) == Some(*b)) {
                let offset = u64::from(run[0]) * u64::from(BLOCK);
                if offset >= size || Instant::now() >= deadline {
                    break;
                }
                let range = libc::radvisory {
                    ra_offset: offset as libc::off_t,
                    ra_count: (size - offset).min(run.len() as u64 * u64::from(BLOCK))
                        as libc::c_int,
                };
                // SAFETY: reader owns a live descriptor. The kernel copies
                // this range without reading into user memory.
                if unsafe { libc::fcntl(reader.as_raw_fd(), libc::F_RDADVISE, &range) } < 0 {
                    break;
                }
            }
        });
        if let Err(error) = launch {
            crate::log::warn(
                "context",
                &format!("read-ahead thread unavailable: {error}"),
            );
            break;
        }
    }
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saving_an_observation_keeps_the_advisory_file_until_sqlite_closes() -> Result<()> {
        let _dir = crate::db::test_support::ScopedTestDataDir::new_offline("advisory-lifetime");
        drop(crate::db::open_db()?);
        let seed = OnceLock::new();
        let mut recording = begin_first("repo", &seed).unwrap();
        let conn = crate::db::open_db_without_vector_maintenance()?;
        READS.set(Some([0, 1].into_iter().collect()));
        recording.record(&conn);
        drop(recording);
        drop(conn);

        let advisory = OnceLock::new();
        let mut recording = begin_first("repo", &advisory).unwrap();
        let weak = Arc::downgrade(advisory.get().unwrap().as_ref().unwrap());
        let conn = crate::db::open_db_without_vector_maintenance()?;
        conn.execute_batch("BEGIN IMMEDIATE")?;
        READS.set(Some([0, 1, 2].into_iter().collect()));
        recording.record(&conn);
        assert_eq!(
            read_hint(&recording.path, recording.hint.project)?,
            [0, 1, 2]
        );
        drop(recording);
        assert!(begin_first("other-repo", &advisory).is_none());
        assert!(weak.upgrade().is_some());
        conn.execute_batch("ROLLBACK")?;
        drop(conn);
        drop(advisory);
        Ok(())
    }

    #[test]
    fn compare_read_coverage_with_last_saved_sample_in_both_directions() {
        let saved = (0..100).collect::<Vec<_>>();
        assert!(still_representative(&saved, &(1..101).collect()));
        assert!(!still_representative(&saved, &(2..102).collect()));
        assert!(!still_representative(&saved, &(0..98).collect()));
        assert!(!still_representative(&saved, &(0..102).collect()));
        assert!(!still_representative(&[], &[1].into_iter().collect()));
    }

    #[test]
    fn hints_ignore_slot_collisions_and_reject_bad_ranges_or_links() -> Result<()> {
        let dir = crate::db::test_support::ScopedTestDataDir::new_offline("page-hint");
        std::fs::create_dir_all(&dir.path)?;
        let path = dir.path.join("hint");
        let mut recording = Recording {
            path: path.clone(),
            hint: Hint {
                project: [3; 32],
                blocks: vec![0, 4, 10],
            },
        };
        recording.save()?;
        assert_eq!(read_hint(&path, [3; 32])?, vec![0, 4, 10]);
        assert!(read_hint(&path, [4; 32])?.is_empty());
        for invalid in [vec![3, 3], vec![3, 0], (0..=MAX_BLOCKS as u32).collect()] {
            recording.hint.blocks = invalid;
            recording.save()?;
            assert!(read_hint(&path, [3; 32])?.is_empty());
        }
        let other = dir.path.join("other");
        std::fs::rename(&path, &other)?;
        let before = std::fs::read(&other)?;
        std::os::unix::fs::symlink(&other, &path)?;
        assert!(read_hint(&path, [3; 32]).is_err());
        assert!(recording.save().is_err());
        assert_eq!(std::fs::read(&other)?, before);
        Ok(())
    }
}
