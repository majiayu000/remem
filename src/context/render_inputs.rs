use std::time::Instant;

use anyhow::Result;
use rusqlite::Connection;

use super::injection_gate::compute_data_version_hint;
use super::invocation::ContextInvocation;
use super::policy::ContextPolicy;
use super::query::load_context_data_with_lessons;
use super::types::{ContextLoadError, ContextRequest, LoadedContext};
use crate::memory::{
    lesson::{list_lessons_for_context, LessonMemory},
    preference, Memory,
};
use crate::perf::PhaseTiming;

/// Ordered SQL results before current-truth, topic or poisoning filters.
/// A strict precheck may have read only the leading lessons.
pub(super) struct SectionRows {
    pub(super) lessons: Result<Vec<LessonMemory>>,
    pub(super) preferences: Result<(Vec<Memory>, Vec<Memory>)>,
    lesson_limit: usize,
}

impl SectionRows {
    #[cfg(target_os = "macos")]
    fn copy_for_hint(&self) -> Option<Self> {
        Some(Self {
            lessons: Ok(self.lessons.as_ref().ok()?.clone()),
            preferences: Ok(self.preferences.as_ref().ok()?.clone()),
            lesson_limit: self.lesson_limit,
        })
    }

    pub(super) fn for_render(
        conn: &Connection,
        request: &ContextRequest,
        policy: &ContextPolicy,
    ) -> Self {
        let limit = policy
            .lesson_hint_limit()
            .max(policy.limits.candidate_fetch_limit);
        Self::load(conn, request, policy, limit)
    }

    pub(super) fn load(
        conn: &Connection,
        request: &ContextRequest,
        policy: &ContextPolicy,
        lesson_limit: usize,
    ) -> Self {
        let limits = &policy.limits;
        let lessons = list_lessons_for_context(
            conn,
            &request.project,
            request.current_branch.as_deref(),
            lesson_limit as i64,
        );
        let preferences = preference::query_preference_rows(
            conn,
            &request.project,
            limits.preference_project_limit,
            limits.preference_global_limit,
        );
        // A failed section read must not be hidden by a prior helper result.
        #[cfg(unix)]
        if lessons.is_err() || preferences.is_err() {
            super::warm::discard();
        }
        Self {
            lessons,
            preferences,
            lesson_limit,
        }
    }
}

#[derive(Clone)]
pub(in crate::context) struct ContextRenderInputs {
    pub(in crate::context) loaded: LoadedContext,
    pub(in crate::context) preference_output: String,
    pub(in crate::context) preference_details: preference::PreferenceRenderDetails,
    pub(in crate::context) load_timing: crate::perf::PhaseTiming,
    pub(in crate::context) preference_timing: crate::perf::PhaseTiming,
}

#[cfg(target_os = "macos")]
fn change_marker(conn: &Connection) -> rusqlite::Result<(i64, u64)> {
    // data_version only detects commits from other connections. Compare it
    // on the same handle and include local writes from the render itself.
    let version = conn.query_row("PRAGMA main.data_version", [], |r| r.get(0))?;
    Ok((version, conn.total_changes()))
}

pub(super) fn load_gated_render_inputs(
    conn: &Connection,
    request: &ContextRequest,
    invocation: &ContextInvocation,
    debug: bool,
    policy: &ContextPolicy,
    prechecked: Option<(SectionRows, Option<String>)>,
) -> (ContextRenderInputs, Option<String>, PhaseTiming) {
    let start = Instant::now();
    let elapsed = || PhaseTiming::elapsed("section_rows_and_version", start);
    let read_rows = || SectionRows::for_render(conn, request, policy);
    let load = |rows: Option<SectionRows>| {
        let read = || {
            load_context_render_inputs_with_rows(
                conn,
                request,
                debug,
                policy,
                rows.unwrap_or_else(read_rows),
            )
        };
        #[cfg(unix)]
        let inputs = super::warm::render_inputs(read);
        #[cfg(not(unix))]
        let inputs = read();
        inputs
    };
    if let Some((rows, version)) = prechecked {
        let timing = elapsed();
        return (load(Some(rows)), version, timing);
    }
    let log_skip = |error: &anyhow::Error| {
        crate::log::warn(
            "context-gate",
            &format!("render_data_version_skip error={error}"),
        );
    };
    #[cfg(target_os = "macos")]
    let before = if crate::runtime_config::hook_runtime_mode()
        && request.session_id.is_some()
        && !super::warm::is_helper()
    {
        change_marker(conn).ok()
    } else {
        None
    };
    // On a warm hit neither the version nor the cached inputs need new
    // section queries. A miss can share a single ordered result with both.
    let rows = std::cell::OnceCell::new();
    let sections = || rows.get_or_init(read_rows);
    #[cfg(target_os = "macos")]
    if let Some((before, sample)) =
        before.and_then(|mark| Some((mark, sections().copy_for_hint()?)))
    {
        let rows = rows.into_inner();
        let fingerprint = |db: &Connection| {
            compute_data_version_hint(db, request, invocation, policy, || &sample)
        };
        return std::thread::scope(|scope| {
            let reader = std::thread::Builder::new().spawn_scoped(scope, || {
                crate::db::context_pages::collect_reader(|| {
                    let result =
                        crate::db::open_db_read_only_current().and_then(|db| fingerprint(&db));
                    (result, elapsed())
                })
            });
            let Ok(reader) = reader else {
                let version = fingerprint(conn).inspect_err(log_skip).ok();
                let timing = elapsed();
                return (load(rows), version, timing);
            };
            let inputs = load(rows);
            let ((result, timing), blocks) = reader
                .join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
            crate::db::context_pages::include_reader(blocks);
            // A concurrent commit can make two valid reads describe different
            // database states. Never let that hint suppress the next render.
            let version = result
                .inspect_err(log_skip)
                .ok()
                .filter(|_| change_marker(conn).ok() == Some(before));
            (inputs, version, timing)
        });
    }
    let version = compute_data_version_hint(conn, request, invocation, policy, sections)
        .inspect_err(log_skip)
        .ok();
    let timing = elapsed();
    (load(rows.into_inner()), version, timing)
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn render_marker_detects_both_connections_without_confusing_reads_with_writes() -> Result<()> {
    let _dir = crate::db::test_support::ScopedTestDataDir::new_offline("render-marker");
    let main = crate::db::open_db()?;
    let writer = crate::db::open_db_without_vector_maintenance()?;
    main.execute_batch("CREATE TABLE version_fixture(id INTEGER PRIMARY KEY)")?;
    let initial = change_marker(&main)?;
    let other = crate::db::open_db_read_only_current()?;
    other.execute_batch("SELECT * FROM version_fixture")?;
    assert_eq!(initial, change_marker(&main)?);
    writer.execute("INSERT INTO version_fixture VALUES (1)", [])?;
    let next = change_marker(&main)?;
    assert_ne!(initial.0, next.0);
    assert_eq!(initial.1, next.1);
    main.execute("INSERT INTO version_fixture VALUES (2)", [])?;
    assert_ne!(next.1, change_marker(&main)?.1);
    Ok(())
}

pub(in crate::context) fn load_context_render_inputs(
    conn: &Connection,
    request: &ContextRequest,
    debug: bool,
    policy: &ContextPolicy,
) -> ContextRenderInputs {
    load_context_render_inputs_with_rows(
        conn,
        request,
        debug,
        policy,
        SectionRows::load(conn, request, policy, policy.limits.candidate_fetch_limit),
    )
}

pub(super) fn load_context_render_inputs_with_rows(
    conn: &Connection,
    request: &ContextRequest,
    debug: bool,
    policy: &ContextPolicy,
    rows: SectionRows,
) -> ContextRenderInputs {
    let load_start = Instant::now();
    let limit = policy.limits.candidate_fetch_limit;
    // Only a full, shorter precheck leaves the remaining candidates unknown.
    let lessons = match rows.lessons {
        Ok(values) if rows.lesson_limit < limit && values.len() == rows.lesson_limit => None,
        Ok(mut values) => {
            values.truncate(limit);
            Some(Ok(values))
        }
        Err(error) => Some(Err(error)),
    };
    let mut loaded = load_context_data_with_lessons(
        conn,
        &request.project,
        request.current_branch.as_deref(),
        policy,
        debug,
        lessons,
    );
    let load_timing = crate::perf::PhaseTiming::elapsed("load_context_data", load_start);

    let preference_start = Instant::now();
    let (preference_output, preference_details) =
        match rows.preferences.and_then(|(project, global)| {
            let mut output = String::new();
            let details = preference::render_preference_rows(
                &mut output,
                conn,
                &request.cwd,
                project,
                global,
                policy.limits.preference_char_limit,
            )?;
            Ok((output, details))
        }) {
            Ok(rendered) => rendered,
            Err(error) => {
                let message = format!(
                    "failed to render preferences for {}: {error}",
                    request.project
                );
                crate::log::error("context", &message);
                loaded
                    .errors
                    .push(ContextLoadError::new("preferences", message));
                (
                    String::new(),
                    preference::PreferenceRenderDetails::default(),
                )
            }
        };
    let preference_timing =
        crate::perf::PhaseTiming::elapsed("render_preferences", preference_start);

    ContextRenderInputs {
        loaded,
        preference_output,
        preference_details,
        load_timing,
        preference_timing,
    }
}

pub(in crate::context) fn render_preferences_to_buffer(
    conn: &Connection,
    project: &str,
    cwd: &str,
    policy: &ContextPolicy,
) -> Result<(String, preference::PreferenceRenderDetails)> {
    let mut output = String::new();
    let limits = &policy.limits;
    let details = preference::render_preferences_with_context_details(
        &mut output,
        conn,
        project,
        cwd,
        limits.preference_project_limit,
        limits.preference_global_limit,
        limits.preference_char_limit,
    )?;
    Ok((output, details))
}
