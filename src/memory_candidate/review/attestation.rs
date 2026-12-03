//! GH-1153: chat-confirmed single approvals.
//!
//! An agent approves a candidate and cites the captured `user_prompt_submit`
//! event in which the user confirmed it. remem checks the citation inside the
//! approval transaction and records it; G2 re-checks it at read time. The
//! citation shows the user said something in that project at that time, not
//! which candidates they meant.
use std::collections::HashMap;

use anyhow::{bail, Result};
use rusqlite::{params, Connection, OptionalExtension};

use super::{CandidateRow, ReviewActionSource, ReviewMeta};

pub(crate) const CHAT_CONFIRMATION_V1: &str = "chat_confirmation_v1";
pub(crate) const CONFIRMATION_EVENT_TYPE: &str = "user_prompt_submit";
/// Approval must happen within this many seconds of the cited message.
pub(crate) const CONFIRMATION_MAX_AGE_SECS: i64 = 7200;
/// One user message may confirm at most this many candidates.
pub(crate) const CONFIRMATION_MAX_CANDIDATES: i64 = 20;

/// A cited captured event, as both the approval check and the G2 verifier read it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ConfirmationEvent {
    pub event_type: String,
    pub project: Option<String>,
    pub created_at_epoch: i64,
}

pub(crate) fn load_confirmation_event(
    conn: &Connection,
    event_id: i64,
) -> Result<Option<ConfirmationEvent>> {
    Ok(conn
        .query_row(
            "SELECT e.event_type, p.project_path, e.created_at_epoch
             FROM captured_events e
             LEFT JOIN projects p ON p.id = e.project_id
             WHERE e.id = ?1",
            [event_id],
            |row| {
                Ok(ConfirmationEvent {
                    event_type: row.get(0)?,
                    project: row.get(1)?,
                    created_at_epoch: row.get(2)?,
                })
            },
        )
        .optional()?)
}

/// Alias-aware project match, cached per caller batch only.
#[derive(Default)]
pub(crate) struct ProjectMatcher {
    filter_values: HashMap<String, Vec<String>>,
}

impl ProjectMatcher {
    pub(crate) fn same_project(
        &mut self,
        conn: &Connection,
        candidate_project: &str,
        event_project: &str,
    ) -> Result<bool> {
        if !self.filter_values.contains_key(candidate_project) {
            let values = crate::project_alias::project_filter_values(conn, candidate_project)?;
            self.filter_values
                .insert(candidate_project.to_string(), values);
        }
        Ok(self.filter_values[candidate_project]
            .iter()
            .any(|value| value == event_project))
    }
}

/// The project a candidate is routed to, falling back to where it came from.
pub(crate) fn candidate_project<'a>(
    target_project: Option<&'a str>,
    source_project: Option<&'a str>,
    project: Option<&'a str>,
) -> Option<&'a str> {
    target_project.or(source_project).or(project)
}

/// Rules that hold for the lifetime of the proof: type, project, ordering.
/// Returns the stable error name of the first failed rule.
pub(crate) fn durable_rule_failure(
    conn: &Connection,
    matcher: &mut ProjectMatcher,
    event: &ConfirmationEvent,
    candidate_project: Option<&str>,
    candidate_created_at_epoch: i64,
) -> Result<Option<&'static str>> {
    if event.event_type != CONFIRMATION_EVENT_TYPE {
        return Ok(Some("confirmation_event_not_user_prompt"));
    }
    let same_project = match (candidate_project, event.project.as_deref()) {
        (Some(candidate), Some(event_project)) => {
            matcher.same_project(conn, candidate, event_project)?
        }
        _ => false,
    };
    if !same_project {
        return Ok(Some("confirmation_event_wrong_project"));
    }
    if event.created_at_epoch < candidate_created_at_epoch {
        return Ok(Some("confirmation_event_before_candidate"));
    }
    Ok(None)
}

/// Approval-time citation check. Runs in the approval transaction before any
/// write, so a failed rule aborts with no state change.
pub(super) fn ensure_confirmation_event(
    conn: &Connection,
    row: &CandidateRow,
    meta: &ReviewMeta,
) -> Result<()> {
    let Some(event_id) = meta.confirmation_event_id else {
        return Ok(());
    };
    if meta.action_source != ReviewActionSource::Single || meta.batch_id.is_some() {
        bail!("confirmation_event_batch_unsupported: batch approvals cannot cite a confirmation");
    }
    let Some(event) = load_confirmation_event(conn, event_id)? else {
        bail!("confirmation_event_missing: captured event {event_id} does not exist");
    };
    let project = candidate_project(
        row.target_project.as_deref(),
        row.source_project.as_deref(),
        row.project.as_deref(),
    );
    if let Some(failure) = durable_rule_failure(
        conn,
        &mut ProjectMatcher::default(),
        &event,
        project,
        row.created_at_epoch,
    )? {
        bail!(
            "{failure}: captured event {event_id} (type={}, project={}) cannot confirm candidate {} (project={})",
            event.event_type,
            event.project.as_deref().unwrap_or("<none>"),
            row.id,
            project.unwrap_or("<none>")
        );
    }
    let age = chrono::Utc::now().timestamp() - event.created_at_epoch;
    if age > CONFIRMATION_MAX_AGE_SECS {
        bail!(
            "confirmation_event_expired: captured event {event_id} is {age}s old; cite a user message from the last {CONFIRMATION_MAX_AGE_SECS}s"
        );
    }
    let cited: i64 = conn.query_row(
        "SELECT COUNT(*) FROM memory_candidates
         WHERE review_confirmation_event_id = ?1 AND review_attestation = ?2",
        params![event_id, CHAT_CONFIRMATION_V1],
        |row| row.get(0),
    )?;
    if cited >= CONFIRMATION_MAX_CANDIDATES {
        bail!(
            "confirmation_event_cap_reached: captured event {event_id} already confirms {cited} candidates (limit {CONFIRMATION_MAX_CANDIDATES})"
        );
    }
    Ok(())
}

/// Most recent captured user message for one host session, for agents that
/// need an event id to cite.
pub(crate) fn latest_user_prompt_event(
    conn: &Connection,
    host: &str,
    session_id: &str,
) -> Result<Option<(i64, i64)>> {
    Ok(conn
        .query_row(
            "SELECT e.id, e.created_at_epoch
             FROM captured_events e
             JOIN hosts h ON h.id = e.host_id
             WHERE h.name = ?1 AND e.session_id = ?2 AND e.event_type = ?3
             ORDER BY e.id DESC LIMIT 1",
            params![host, session_id, CONFIRMATION_EVENT_TYPE],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?)
}

/// Review binding carried into the activation receipt's provenance. The
/// confirmation components are appended only when present so unattested
/// bindings stay byte-identical to the pre-GH-1153 value.
#[allow(clippy::too_many_arguments)]
pub(crate) fn review_binding_sha256(
    actor: &str,
    action_source: &str,
    batch_id: Option<&str>,
    reason: Option<&str>,
    review_status: &str,
    acknowledged_pattern_id: Option<&str>,
    acknowledged_pattern_version: Option<i64>,
    confirmation_event_id: Option<i64>,
) -> String {
    let version = acknowledged_pattern_version.unwrap_or_default().to_string();
    let event = confirmation_event_id.map(|id| id.to_string());
    let mut parts = vec![
        actor,
        action_source,
        batch_id.unwrap_or(""),
        reason.unwrap_or(""),
        review_status,
        acknowledged_pattern_id.unwrap_or(""),
        version.as_str(),
    ];
    if let Some(event) = event.as_deref() {
        parts.extend([
            "attestation",
            CHAT_CONFIRMATION_V1,
            "confirmation_event",
            event,
        ]);
    }
    crate::memory::activation::payload_sha256(&parts)
}

/// Single approval entry point for the CLI and HTTP routes. A citation is
/// optional; without one the approval is recorded unattested, as before.
pub(crate) fn approve_candidate_cited(
    conn: &mut Connection,
    id: i64,
    acknowledged_pattern_id: Option<&str>,
    acknowledged_dream_review_token: Option<&str>,
    confirmation_event_id: Option<i64>,
) -> Result<Option<i64>> {
    let mut meta = ReviewMeta::single(super::default_review_actor());
    meta.confirmation_event_id = confirmation_event_id;
    super::approval::approve_candidate_with_meta_and_ack(
        conn,
        id,
        &meta,
        acknowledged_pattern_id,
        acknowledged_dream_review_token,
    )
    .map(|outcome| outcome.map(|outcome| outcome.memory_id))
}
