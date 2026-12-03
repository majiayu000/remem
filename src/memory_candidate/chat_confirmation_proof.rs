//! GH-1153: read-only, batch-scoped proof that a below-floor memory is the
//! exact payload of a single human approval that cites the user's captured
//! chat confirmation.
use std::collections::BTreeSet;

use anyhow::Result;
use rusqlite::Connection;

use crate::memory::activation::ExpectedActiveMemory;

use super::review::attestation::{
    candidate_project, durable_rule_failure, ConfirmationEvent, ProjectMatcher,
};
use super::review::{review_binding_sha256, CHAT_CONFIRMATION_V1};

/// SQLite bound-parameter budget; ids travel as one JSON array per chunk.
const CHAT_CONFIRMATION_PROOF_CHUNK_SIZE: usize = 900;

struct ChatConfirmationProof {
    memory_id: i64,
    candidate_id: i64,
    review_actor: String,
    review_reason: Option<String>,
    confirmation_event_id: i64,
    candidate_created_at_epoch: i64,
    target_project: Option<String>,
    source_project: Option<String>,
    project: Option<String>,
    event: ConfirmationEvent,
    memory: ExpectedActiveMemory,
    provenance_ref: String,
    result_sha256: String,
}

/// The caller supplies rows that failed the ordinary confidence check and were
/// not proven by the summary verifier. A memory is proven only when its source
/// candidate is a chat-confirmed single approval whose cited event still
/// exists and still satisfies the type, project, and ordering rules, and the
/// memory's latest activation receipt is that approval's operator promotion
/// with a result hash equal to the current payload. Anything else fails closed.
pub(crate) fn chat_confirmation_confidence_proofs(
    conn: &Connection,
    memory_ids: &[i64],
) -> Result<BTreeSet<i64>> {
    let mut verified = BTreeSet::new();
    let mut matcher = ProjectMatcher::default();
    for chunk in memory_ids.chunks(CHAT_CONFIRMATION_PROOF_CHUNK_SIZE) {
        verified.extend(verify_chunk(conn, chunk, &mut matcher)?);
    }
    Ok(verified)
}

fn verify_chunk(
    conn: &Connection,
    memory_ids: &[i64],
    matcher: &mut ProjectMatcher,
) -> Result<BTreeSet<i64>> {
    if memory_ids.is_empty() {
        return Ok(BTreeSet::new());
    }
    let mut stmt = conn.prepare(
        "WITH latest_receipts AS (
             SELECT result_memory_id, MAX(rowid) AS receipt_rowid
             FROM memory_activation_requests
             WHERE result_memory_id IN (SELECT value FROM json_each(?1))
             GROUP BY result_memory_id
         )
         SELECT m.id, c.id, c.review_actor, c.review_reason, c.review_confirmation_event_id,
                c.created_at_epoch, c.target_project, c.source_project, cp.project_path,
                e.event_type, ep.project_path, e.created_at_epoch,
                m.title, m.content, m.memory_type, m.topic_key, m.files,
                m.evidence_event_ids, m.source_candidate_id,
                r.provenance_ref, r.result_sha256
         FROM memories m
         JOIN memory_candidates c ON c.id = m.source_candidate_id
         LEFT JOIN projects cp ON cp.id = c.project_id
         JOIN captured_events e ON e.id = c.review_confirmation_event_id
         LEFT JOIN projects ep ON ep.id = e.project_id
         JOIN latest_receipts lr ON lr.result_memory_id = m.id
         JOIN memory_activation_requests r ON r.rowid = lr.receipt_rowid
         WHERE m.id IN (SELECT value FROM json_each(?1))
           AND m.status = 'active'
           AND c.review_status = 'approved'
           AND c.review_attestation = ?2
           AND c.review_action_source = 'single' AND c.review_batch_id IS NULL
           AND c.review_actor IS NOT NULL AND c.reviewed_at_epoch IS NOT NULL
           AND c.quarantine_pattern_id IS NULL AND c.quarantine_pattern_version IS NULL
           AND c.acknowledged_pattern_id IS NULL AND c.acknowledged_pattern_version IS NULL
           AND c.acknowledged_at_epoch IS NULL
           AND m.acknowledged_pattern_id IS NULL
           AND m.confidence = c.confidence
           AND r.route_kind = 'candidate_promotion' AND r.actor_kind = 'operator'
           AND r.source_operation = 'candidate_promotion' AND r.provenance_kind = 'candidate'
           AND r.poisoning_verdict = 'upstream_validated'
         ORDER BY m.id",
    )?;
    let rows = stmt.query_map(
        rusqlite::params![serde_json::to_string(memory_ids)?, CHAT_CONFIRMATION_V1],
        |row| {
            Ok(ChatConfirmationProof {
                memory_id: row.get(0)?,
                candidate_id: row.get(1)?,
                review_actor: row.get(2)?,
                review_reason: row.get(3)?,
                confirmation_event_id: row.get(4)?,
                candidate_created_at_epoch: row.get(5)?,
                target_project: row.get(6)?,
                source_project: row.get(7)?,
                project: row.get(8)?,
                event: ConfirmationEvent {
                    event_type: row.get(9)?,
                    project: row.get(10)?,
                    created_at_epoch: row.get(11)?,
                },
                memory: ExpectedActiveMemory {
                    title: row.get(12)?,
                    content: row.get(13)?,
                    memory_type: row.get(14)?,
                    topic_key: row.get(15)?,
                    files: row.get(16)?,
                    evidence_event_ids: row.get(17)?,
                    source_candidate_id: row.get(18)?,
                },
                provenance_ref: row.get(19)?,
                result_sha256: row.get(20)?,
            })
        },
    )?;
    let rows = crate::db::query::collect_rows(rows)?;
    let mut verified = BTreeSet::new();
    for row in rows {
        let project = candidate_project(
            row.target_project.as_deref(),
            row.source_project.as_deref(),
            row.project.as_deref(),
        );
        if durable_rule_failure(
            conn,
            matcher,
            &row.event,
            project,
            row.candidate_created_at_epoch,
        )?
        .is_none()
            && receipt_binds_confirmed_review(&row)
        {
            verified.insert(row.memory_id);
        }
    }
    Ok(verified)
}

fn receipt_binds_confirmed_review(row: &ChatConfirmationProof) -> bool {
    if row.memory.sha256() != row.result_sha256 {
        return false;
    }
    let binding = review_binding_sha256(
        &row.review_actor,
        "single",
        None,
        row.review_reason.as_deref(),
        "approved",
        None,
        None,
        Some(row.confirmation_event_id),
    );
    let Some(rest) = row
        .provenance_ref
        .strip_prefix(&format!("candidate:{}:evidence:", row.candidate_id))
    else {
        return false;
    };
    rest.strip_suffix(&format!(":review:{binding}"))
        .is_some_and(|payload| {
            payload.len() == 64 && payload.bytes().all(|byte| byte.is_ascii_hexdigit())
        })
}

#[cfg(test)]
#[path = "chat_confirmation_proof_tests.rs"]
mod tests;
