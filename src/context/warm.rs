//! One working set per local SessionStart helper. Only the synchronous render
//! runs inside ACTIVE. Ordinary CLI, MCP and evaluation calls stay uncached.
use std::cell::RefCell;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use anyhow::Result;
use rusqlite::Connection;

use super::invocation::ContextInvocation;
use super::render_inputs::ContextRenderInputs;
use crate::retrieval::search::common::WeightedRankedHit;

mod socket;
pub(super) use socket::dispatch;
pub(crate) use socket::{is_helper, serve};

#[cfg(test)]
mod tests;

struct FtsPage {
    query: String,
    excluded: Vec<String>,
    limit: i64,
    hits: Vec<WeightedRankedHit>,
}

struct Cache {
    since: i64,
    until: i64,
    cwd: String,
    project: String,
    branch: Option<String>,
    host: super::host::HostKind,
    claude_md: String,
    inputs: Option<ContextRenderInputs>,
    fts: Option<FtsPage>,
    version: Option<([u8; 32], sha2::Sha256)>,
}

thread_local! {
    static ACTIVE: RefCell<Option<Cache>> = const { RefCell::new(None) };
}

impl Cache {
    fn refresh(
        previous: Option<Self>,
        conn: &Connection,
        invocation: &ContextInvocation,
        branch: &Option<String>,
    ) -> Result<Self> {
        let now = chrono::Utc::now().timestamp();
        let claude_md = super::injection_gate::claude_md_fingerprint(&invocation.cwd)?;
        if let Some(cache) = previous {
            if (cache.since..cache.until).contains(&now)
                && cache.cwd == invocation.cwd
                && cache.host == invocation.host
                && cache.claude_md == claude_md
                && cache.project == invocation.project
                && cache.branch == *branch
            {
                return Ok(cache);
            }
        }
        // FTS and the strict gate can change with no transaction. Include all
        // owners so global lessons and project aliases expire on time too.
        let until = conn.query_row(
            "SELECT min(
                coalesce((SELECT min(expires_at_epoch) FROM memories
                          WHERE status='active' AND expires_at_epoch > ?1), ?2),
                coalesce((SELECT min(stale_after_epoch) FROM memory_lessons
                          WHERE stale_after_epoch > ?1), ?2), ?2)",
            (now, (now.div_euclid(86_400) + 1) * 86_400),
            |row| row.get(0),
        )?;
        Ok(Self {
            since: now,
            until,
            cwd: invocation.cwd.clone(),
            host: invocation.host,
            claude_md,
            project: invocation.project.clone(),
            branch: branch.clone(),
            inputs: None,
            fts: None,
            version: None,
        })
    }
}

// Only reuse a name that Git has already resolved. Revalidate the
// symbolic HEAD and both ref stores, including branches in packed-refs.
#[derive(PartialEq)]
struct BranchKey {
    project: String,
    name: String,
    loose: Option<(u64, i64, i64)>,
    packed: Option<(u64, i64, i64)>,
    configs: Vec<Option<(u64, i64, i64)>>,
}

impl BranchKey {
    fn read(request: &ContextInvocation) -> Option<Self> {
        let git = Path::new(&request.project).join(".git");
        let head = std::fs::read_to_string(git.join("HEAD")).ok()?;
        let reference = head.trim_end().strip_prefix("ref: ")?;
        if !crate::project_id::git_ref_name_is_valid(reference)
            || git.join("commondir").try_exists().ok()?
        {
            return None;
        }
        let name = reference.strip_prefix("refs/heads/")?;
        let stamp = |path: &Path| match path.symlink_metadata() {
            Ok(m) if m.is_file() => Some(Some((m.ino(), m.ctime(), m.ctime_nsec()))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(None),
            _ => None,
        };
        let loose = stamp(&git.join("refs/heads").join(name))?;
        let packed = stamp(&git.join("packed-refs"))?;
        if (loose.is_none() && packed.is_none())
            || stamp(&git.join("refs/tags").join(name))?.is_some()
        {
            return None;
        }
        // The client resolves the project on every hook. The helper only
        // needs to parse config again when a relevant file changed.
        let mut paths = crate::project_id::default_git_config_paths();
        paths.extend([git.join("config"), git.join("config.worktree")]);
        let configs = paths.iter().map(|p| stamp(p)).collect::<Option<_>>()?;
        Some(Self {
            project: request.project.clone(),
            configs,
            name: name.to_owned(),
            loose,
            packed,
        })
    }
}

struct Session {
    conn: Connection,
    db_version: i64,
    cache: Option<Cache>,
    branch: Option<BranchKey>,
}

impl Session {
    fn open() -> Result<Self> {
        let conn = crate::db::open_db_without_vector_maintenance()?;
        Ok(Self {
            db_version: conn.query_row("PRAGMA data_version", [], |row| row.get(0))?,
            conn,
            cache: None,
            branch: None,
        })
    }

    fn refresh_store(&mut self) -> Result<()> {
        let version: i64 = self
            .conn
            .query_row("PRAGMA data_version", [], |row| row.get(0))?;
        if version != self.db_version {
            self.cache = None;
            // A writer can also be a different remem build doing a migration.
            crate::migrate::ensure_schema_current(&self.conn)?;
            crate::memory::retrieval_enrichment::enforce_binary_policy_floor(&self.conn)?;
            self.db_version = version;
        }
        Ok(())
    }

    fn render(&mut self, invocation: ContextInvocation) -> Result<String> {
        let branch = self.branch(&invocation);
        if let Err(error) = self.refresh_store() {
            self.cache = None;
            crate::log::warn("context", &format!("reopening context store: {error:#}"));
            // Preserve the normal hook-specific database error output.
            return super::render::generate_with_connection(&invocation, true, || branch, None);
        }
        let cache = Cache::refresh(self.cache.take(), &self.conn, &invocation, &branch)
            .map_err(|e| crate::log::warn("context", &format!("cache disabled: {e:#}")))
            .ok();
        ACTIVE.set(cache);
        let result =
            super::render::generate_with_connection(&invocation, true, || branch, Some(&self.conn));
        let cache = ACTIVE.take();
        if result.is_ok() {
            self.cache = cache;
        }
        result
    }

    fn branch(&mut self, invocation: &ContextInvocation) -> Option<String> {
        let key = BranchKey::read(invocation);
        if let Some(key) = &key {
            if self.branch.as_ref() == Some(key) {
                return Some(key.name.clone());
            }
        }
        let branch = crate::db::detect_git_branch(&invocation.cwd);
        self.branch = key.filter(|key| {
            Some(&key.name) == branch.as_ref()
                && crate::project_id::plain_context_worktree(&invocation.cwd, &invocation.project)
        });
        branch
    }
}

pub(super) fn discard() {
    ACTIVE.set(None);
}

pub(super) fn version(prefix: [u8; 32]) -> Option<sha2::Sha256> {
    ACTIVE.with_borrow(|cache| {
        let (key, value) = cache.as_ref()?.version.as_ref()?;
        (*key == prefix).then(|| value.clone())
    })
}

pub(super) fn remember_version(prefix: [u8; 32], value: &sha2::Sha256) {
    ACTIVE.with_borrow_mut(|cache| {
        if let Some(cache) = cache {
            cache.version = Some((prefix, value.clone()));
        }
    });
}

pub(super) fn fts_hits(
    query: &str,
    excluded: &[&str],
    limit: i64,
) -> Option<Vec<WeightedRankedHit>> {
    ACTIVE.with_borrow(|cache| {
        let page = cache.as_ref()?.fts.as_ref()?;
        (page.query == query && page.excluded == excluded && page.limit == limit)
            .then(|| page.hits.clone())
    })
}

pub(super) fn remember_fts_hits(
    query: &str,
    excluded: &[&str],
    limit: i64,
    hits: &[WeightedRankedHit],
) {
    ACTIVE.with_borrow_mut(|cache| {
        if let Some(cache) = cache {
            cache.fts = Some(FtsPage {
                query: query.to_owned(),
                excluded: excluded.iter().map(|s| s.to_string()).collect(),
                limit,
                hits: hits.to_owned(),
            });
        }
    });
}

pub(super) fn render_inputs(load: impl FnOnce() -> ContextRenderInputs) -> ContextRenderInputs {
    let now = chrono::Utc::now().timestamp();
    let cached = ACTIVE.with_borrow(|cache| {
        let inputs = cache.as_ref()?.inputs.as_ref()?;
        (inputs.loaded.render_reference_epoch == now).then(|| inputs.clone())
    });
    if let Some(mut inputs) = cached {
        inputs.load_timing.elapsed_ms = 0;
        inputs.preference_timing.elapsed_ms = 0;
        inputs.loaded.load_phase_timings.clear();
        return inputs;
    }
    let inputs = load();
    if !inputs.loaded.errors.is_empty()
        || inputs
            .loaded
            .rerank
            .as_ref()
            .is_some_and(|stage| stage.requested && !stage.applied)
    {
        discard();
    } else {
        ACTIVE.with_borrow_mut(|cache| {
            if let Some(cache) = cache {
                cache.inputs = Some(inputs.clone());
            }
        });
    }
    inputs
}
