use std::time::Instant;

use anyhow::Result;
use rusqlite::Connection;

use super::policy::ContextPolicy;
use super::query::load_context_data_with_lessons;
use super::types::{ContextLoadError, ContextRequest, LoadedContext};
use crate::memory::{
    lesson::{list_lessons_for_context, LessonMemory},
    preference, Memory,
};

/// Ordered SQL results before current-truth, topic or poisoning filters.
/// A strict precheck may have read only the leading lessons.
pub(super) struct SectionRows {
    pub(super) lessons: Result<Vec<LessonMemory>>,
    pub(super) preferences: Result<(Vec<Memory>, Vec<Memory>)>,
    lesson_limit: usize,
}

impl SectionRows {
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
