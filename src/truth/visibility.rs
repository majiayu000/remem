//! Deterministic read-only trust/visibility classification for memories.
use anyhow::{Context, Result};
use rusqlite::{params_from_iter, Connection, OptionalExtension, Row as SqlRow};
use serde::Serialize;
use std::collections::{BTreeSet, HashMap};
pub const CURRENT_CONFIDENCE_FLOOR: f64 = 0.80;
/// SQLite caps bound parameters per statement; stay well under it so a large
/// context load still classifies in a handful of statements.
const VISIBILITY_BATCH_CHUNK_SIZE: usize = 900;
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryVisibilityClass {
    Current,
    LegacyUnverified,
    Quarantined,
    Expired,
    Superseded,
    NotYetValid,
    Inactive,
}
impl MemoryVisibilityClass {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Current => "current",
            Self::LegacyUnverified => "legacy_unverified",
            Self::Quarantined => "quarantined",
            Self::Expired => "expired",
            Self::Superseded => "superseded",
            Self::NotYetValid => "not_yet_valid",
            Self::Inactive => "inactive",
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryVisibilityReason {
    CurrentEligible,
    StatusQuarantined,
    ValidityExpired,
    StatusSuperseded,
    ValidityNotYetStarted,
    StatusInactive,
    ProvenanceMissing,
    ProvenanceMalformed,
    ConfidenceMissing,
    ConfidenceBelowFloor,
    ValidityStartMissing,
    MutableStateIdentityMissing,
    RowMissing,
}
impl MemoryVisibilityReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CurrentEligible => "current_eligible",
            Self::StatusQuarantined => "status_quarantined",
            Self::ValidityExpired => "validity_expired",
            Self::StatusSuperseded => "status_superseded",
            Self::ValidityNotYetStarted => "validity_not_yet_started",
            Self::StatusInactive => "status_inactive",
            Self::ProvenanceMissing => "legacy_unverified_provenance_missing",
            Self::ProvenanceMalformed => "legacy_unverified_provenance_malformed",
            Self::ConfidenceMissing => "legacy_unverified_confidence_missing",
            Self::ConfidenceBelowFloor => "legacy_unverified_confidence_below_floor",
            Self::ValidityStartMissing => "legacy_unverified_validity_start_missing",
            Self::MutableStateIdentityMissing => "legacy_unverified_mutable_state_identity_missing",
            Self::RowMissing => "legacy_unverified_row_missing",
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct MemoryVisibility {
    pub classification: MemoryVisibilityClass,
    pub reason: MemoryVisibilityReason,
    pub current_context_eligible: bool,
}
impl MemoryVisibility {
    fn excluded(classification: MemoryVisibilityClass, reason: MemoryVisibilityReason) -> Self {
        Self {
            classification,
            reason,
            current_context_eligible: false,
        }
    }

    /// True when a row the classifier excluded was admitted anyway because the
    /// gate is running in shadow mode. Consumers use this to report what
    /// enforcement *would* have dropped.
    pub fn admitted_by_shadow_mode(&self) -> bool {
        self.current_context_eligible && self.classification != MemoryVisibilityClass::Current
    }
}

/// Rollout control for the G2 current-context gate.
///
/// Enforcement changes which memories reach live context, and on databases with
/// a large pre-provenance history it can exclude nearly the whole active set. An
/// operator needs a way to measure that before and after flipping it, and a way
/// back if injection collapses in production.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CurrentContextGateMode {
    /// Classify and exclude non-current rows. Default.
    Enforce,
    /// Classify and report, but still admit rows that are only excluded for
    /// `legacy_unverified` reasons.
    ///
    /// Lifecycle exclusions (quarantined, expired, superseded, not-yet-valid,
    /// inactive) are pre-existing security and correctness boundaries, not part
    /// of this rollout, so shadow mode never relaxes them.
    Shadow,
}

pub const CURRENT_CONTEXT_GATE_ENV: &str = "REMEM_CURRENT_CONTEXT_GATE";

/// Read the gate mode from [`CURRENT_CONTEXT_GATE_ENV`].
///
/// Unset or unrecognized values fail closed to [`CurrentContextGateMode::Enforce`].
pub fn current_context_gate_mode() -> CurrentContextGateMode {
    match std::env::var(CURRENT_CONTEXT_GATE_ENV)
        .ok()
        .as_deref()
        .map(str::trim)
    {
        Some("shadow") => CurrentContextGateMode::Shadow,
        _ => CurrentContextGateMode::Enforce,
    }
}

fn apply_gate_mode(visibility: MemoryVisibility) -> MemoryVisibility {
    if visibility.current_context_eligible
        || visibility.classification != MemoryVisibilityClass::LegacyUnverified
        || current_context_gate_mode() != CurrentContextGateMode::Shadow
    {
        return visibility;
    }
    MemoryVisibility {
        current_context_eligible: true,
        ..visibility
    }
}
#[derive(Clone)]
struct Row {
    status: String,
    memory_type: String,
    topic_key: Option<String>,
    source_candidate_id: Option<i64>,
    evidence_event_ids: Option<String>,
    source_trust_class: Option<String>,
    confidence: Option<f64>,
    valid_from_epoch: Option<i64>,
    valid_to_epoch: Option<i64>,
    expires_at_epoch: Option<i64>,
    state_key_id: Option<i64>,
    lesson_has_proof: bool,
    candidate_has_proof: bool,
    direct_evidence_resolves: bool,
    state_key_resolves: bool,
    summary_confidence_proof: bool,
    human_confirmation_proof: bool,
}

/// Which confidence proof arm replaced the numeric floor for a memory that
/// G2 admitted below [`CURRENT_CONFIDENCE_FLOOR`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfidenceProofArm {
    /// GH-1105: exact receipt-backed automatic summary promotion.
    SummaryAutoPromotion,
    /// GH-1153: single human approval citing the user's captured chat confirmation.
    ChatConfirmation,
}

impl ConfidenceProofArm {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SummaryAutoPromotion => "summary_auto_promotion",
            Self::ChatConfirmation => "chat_confirmation",
        }
    }
}
const VISIBILITY_PROJECTION_SQL: &str =
    "SELECT id, status, memory_type, topic_key, source_candidate_id, evidence_event_ids,
                source_trust_class,
                COALESCE(confidence, (
                    SELECT candidate.confidence FROM memory_candidates candidate
                    WHERE candidate.id = memories.source_candidate_id
                      AND candidate.review_status IN ('accepted', 'approved', 'auto_promoted')
                )),
                COALESCE(valid_from_epoch, (
                    SELECT candidate.created_at_epoch FROM memory_candidates candidate
                    WHERE candidate.id = memories.source_candidate_id
                      AND candidate.review_status IN ('accepted', 'approved', 'auto_promoted')
                )), valid_to_epoch,
                expires_at_epoch, state_key_id,
                EXISTS(
                    SELECT 1 FROM memory_lessons lesson
                    WHERE lesson.memory_id = memories.id
                      AND lesson.confidence >= 0.80
                      AND trim(COALESCE(lesson.source_evidence, '')) <> ''
                ),
                EXISTS(
                    SELECT 1 FROM memory_candidates candidate
                    WHERE candidate.id = memories.source_candidate_id
                      AND candidate.review_status IN ('accepted', 'approved', 'auto_promoted')
                      AND CASE WHEN json_valid(candidate.evidence_event_ids) THEN
                          json_array_length(candidate.evidence_event_ids) > 0
                          AND NOT EXISTS (
                              SELECT 1 FROM json_each(candidate.evidence_event_ids) evidence
                              LEFT JOIN captured_events event ON event.id = evidence.value
                              WHERE evidence.type <> 'integer' OR event.id IS NULL
                          )
                      ELSE 0 END
                ),
                CASE
                    WHEN evidence_event_ids IS NULL THEN 1
                    WHEN json_valid(evidence_event_ids) THEN
                        json_array_length(evidence_event_ids) > 0
                        AND NOT EXISTS (
                            SELECT 1 FROM json_each(evidence_event_ids) evidence
                            LEFT JOIN captured_events event ON event.id = evidence.value
                            WHERE evidence.type <> 'integer' OR event.id IS NULL
                        )
                    ELSE 0
                END,
                EXISTS(SELECT 1 FROM memory_state_keys state_key
                       WHERE state_key.id = memories.state_key_id
                         AND (memories.owner_scope IS NULL
                              OR state_key.owner_scope = memories.owner_scope)
                         AND state_key.owner_key = COALESCE(memories.owner_key, memories.project)
                         AND state_key.memory_type = memories.memory_type)
         FROM memories WHERE id IN";

fn read_visibility_row(row: &SqlRow<'_>) -> rusqlite::Result<Row> {
    Ok(Row {
        status: row.get(1)?,
        memory_type: row.get(2)?,
        topic_key: row.get(3)?,
        source_candidate_id: row.get(4)?,
        evidence_event_ids: row.get(5)?,
        source_trust_class: row.get(6)?,
        confidence: row.get(7)?,
        valid_from_epoch: row.get(8)?,
        valid_to_epoch: row.get(9)?,
        expires_at_epoch: row.get(10)?,
        state_key_id: row.get(11)?,
        lesson_has_proof: row.get(12)?,
        candidate_has_proof: row.get(13)?,
        direct_evidence_resolves: row.get(14)?,
        state_key_resolves: row.get(15)?,
        summary_confidence_proof: false,
        human_confirmation_proof: false,
    })
}

fn missing_row_visibility() -> MemoryVisibility {
    MemoryVisibility::excluded(
        MemoryVisibilityClass::LegacyUnverified,
        MemoryVisibilityReason::RowMissing,
    )
}

/// Classify many memories in chunked statements.
///
/// Every requested id is present in the result. Ids with no `memories` row stay
/// at the fail-closed `RowMissing` default rather than being omitted, so callers
/// cannot mistake an absent key for an admitted memory.
pub fn classify_memories(
    conn: &Connection,
    memory_ids: &[i64],
    as_of_epoch: i64,
) -> Result<HashMap<i64, MemoryVisibility>> {
    Ok(
        classify_memories_with_proof_arms(conn, memory_ids, as_of_epoch)?
            .into_iter()
            .map(|(id, (visibility, _))| (id, visibility))
            .collect(),
    )
}

/// [`classify_memories`] plus the confidence proof arm that admitted each
/// current row below the floor, if any.
pub fn classify_memories_with_proof_arms(
    conn: &Connection,
    memory_ids: &[i64],
    as_of_epoch: i64,
) -> Result<HashMap<i64, (MemoryVisibility, Option<ConfidenceProofArm>)>> {
    let ids = memory_ids.iter().copied().collect::<BTreeSet<_>>();
    let mut classifications = ids
        .iter()
        .map(|id| (*id, (missing_row_visibility(), None)))
        .collect::<HashMap<_, _>>();
    for chunk in ids
        .iter()
        .copied()
        .collect::<Vec<_>>()
        .chunks(VISIBILITY_BATCH_CHUNK_SIZE)
    {
        let placeholders = std::iter::repeat_n("?", chunk.len())
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!("{VISIBILITY_PROJECTION_SQL} ({placeholders})");
        let mut statement = conn
            .prepare(&sql)
            .context("prepare batch memory trust and visibility classification")?;
        let rows = statement
            .query_map(params_from_iter(chunk.iter()), |row| {
                Ok((row.get::<_, i64>(0)?, read_visibility_row(row)?))
            })
            .context("query batch memory trust and visibility classification")?;
        let rows = rows
            .collect::<rusqlite::Result<Vec<_>>>()
            .context("read batch memory trust and visibility classification row")?;
        let below_floor = rows
            .iter()
            .filter(|(_, row)| {
                classify_row(row, as_of_epoch).reason
                    == MemoryVisibilityReason::ConfidenceBelowFloor
            })
            .map(|(id, _)| *id)
            .collect::<Vec<_>>();
        let summary_proofs =
            crate::memory_candidate::summary_current_confidence_proofs(conn, &below_floor)?;
        let unproven = below_floor
            .iter()
            .copied()
            .filter(|id| !summary_proofs.contains(id))
            .collect::<Vec<_>>();
        let chat_confirmation_proofs =
            crate::memory_candidate::chat_confirmation_confidence_proofs(conn, &unproven)?;
        for (id, mut visibility_row) in rows {
            visibility_row.summary_confidence_proof = summary_proofs.contains(&id);
            visibility_row.human_confirmation_proof = chat_confirmation_proofs.contains(&id);
            let visibility = classify_row(&visibility_row, as_of_epoch);
            let arm = if !visibility.current_context_eligible {
                None
            } else if visibility_row.summary_confidence_proof {
                Some(ConfidenceProofArm::SummaryAutoPromotion)
            } else if visibility_row.human_confirmation_proof {
                Some(ConfidenceProofArm::ChatConfirmation)
            } else {
                None
            };
            classifications.insert(id, (visibility, arm));
        }
    }
    Ok(classifications)
}

/// Confidence proof arm that admitted one memory, for `remem why`.
pub fn confidence_proof_arm(
    conn: &Connection,
    memory_id: i64,
    as_of_epoch: i64,
) -> Result<Option<ConfidenceProofArm>> {
    Ok(
        classify_memories_with_proof_arms(conn, &[memory_id], as_of_epoch)?
            .remove(&memory_id)
            .and_then(|(_, arm)| arm),
    )
}

/// Active memories that are current only because of the GH-1153 chat-confirmation
/// proof. Only memories whose source candidate carries an attestation are
/// classified, so the cost scales with attested approvals, not the store.
pub fn count_chat_confirmation_proof_admissions(
    conn: &Connection,
    as_of_epoch: i64,
) -> Result<i64> {
    let mut statement = conn.prepare(
        "SELECT m.id FROM memories m
         JOIN memory_candidates c ON c.id = m.source_candidate_id
         WHERE m.status = 'active' AND c.review_attestation IS NOT NULL",
    )?;
    let ids = statement
        .query_map([], |row| row.get::<_, i64>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(classify_memories_with_proof_arms(conn, &ids, as_of_epoch)?
        .values()
        .filter(|(_, arm)| *arm == Some(ConfidenceProofArm::ChatConfirmation))
        .count() as i64)
}

pub fn classify_memory(
    conn: &Connection,
    memory_id: i64,
    as_of_epoch: i64,
) -> Result<MemoryVisibility> {
    Ok(classify_memories(conn, &[memory_id], as_of_epoch)?
        .remove(&memory_id)
        .unwrap_or_else(missing_row_visibility))
}

/// Shared G2 gate for every current-context reader.
///
/// SessionStart, UserPromptSubmit, `current_state`, and recall must call this
/// instead of treating `status='active'` as current.
/// Honors [`current_context_gate_mode`]; `classify_memory` keeps reporting the
/// unmodified classification for search, detail, inventory, and doctor.
pub fn admit_for_current_context(
    conn: &Connection,
    memory_id: i64,
    as_of_epoch: i64,
) -> Result<MemoryVisibility> {
    Ok(apply_gate_mode(classify_memory(
        conn,
        memory_id,
        as_of_epoch,
    )?))
}

/// Batched form of [`admit_for_current_context`] for readers that gate a whole
/// candidate set, so a context load costs a few statements instead of one per
/// memory.
pub fn admit_many_for_current_context(
    conn: &Connection,
    memory_ids: &[i64],
    as_of_epoch: i64,
) -> Result<HashMap<i64, MemoryVisibility>> {
    Ok(classify_memories(conn, memory_ids, as_of_epoch)?
        .into_iter()
        .map(|(id, visibility)| (id, apply_gate_mode(visibility)))
        .collect())
}

/// G2 admission for a row whose historical lifecycle window has already been
/// selected by the caller. Stored `stale`/`archived` status must not erase an
/// otherwise proven claim that was current at the requested epoch.
pub fn admit_for_historical_context(
    conn: &Connection,
    memory_id: i64,
    as_of_epoch: i64,
) -> Result<MemoryVisibility> {
    let sql = format!("{VISIBILITY_PROJECTION_SQL} (?1)");
    let row = conn
        .query_row(&sql, [memory_id], read_visibility_row)
        .optional()?
        .ok_or_else(|| anyhow::anyhow!("memory visibility row missing for id={memory_id}"))?;
    let mut historical = row.clone();
    historical.status = "active".to_string();
    historical.valid_to_epoch = None;
    historical.expires_at_epoch = None;
    Ok(apply_gate_mode(classify_row(&historical, as_of_epoch)))
}

fn classify_row(row: &Row, as_of: i64) -> MemoryVisibility {
    if row.status == "quarantined" {
        return MemoryVisibility::excluded(
            MemoryVisibilityClass::Quarantined,
            MemoryVisibilityReason::StatusQuarantined,
        );
    }
    if row.valid_to_epoch.is_some_and(|v| v <= as_of)
        || row.expires_at_epoch.is_some_and(|v| v <= as_of)
    {
        return MemoryVisibility::excluded(
            MemoryVisibilityClass::Expired,
            MemoryVisibilityReason::ValidityExpired,
        );
    }
    if row.status == "superseded" {
        return MemoryVisibility::excluded(
            MemoryVisibilityClass::Superseded,
            MemoryVisibilityReason::StatusSuperseded,
        );
    }
    if row.valid_from_epoch.is_some_and(|v| v > as_of) {
        return MemoryVisibility::excluded(
            MemoryVisibilityClass::NotYetValid,
            MemoryVisibilityReason::ValidityNotYetStarted,
        );
    }
    if row.status != "active" {
        return MemoryVisibility::excluded(
            MemoryVisibilityClass::Inactive,
            MemoryVisibilityReason::StatusInactive,
        );
    }
    let direct_user = row.source_trust_class.as_deref() == Some("user_prompt");
    let explicit_writer_proof = direct_user || row.lesson_has_proof;
    if !explicit_writer_proof {
        if row.source_candidate_id.is_none() && row.evidence_event_ids.is_none() {
            return MemoryVisibility::excluded(
                MemoryVisibilityClass::LegacyUnverified,
                MemoryVisibilityReason::ProvenanceMissing,
            );
        }
        let valid_evidence = row.evidence_event_ids.as_deref().is_none_or(|raw| {
            serde_json::from_str::<Vec<i64>>(raw)
                .ok()
                .is_some_and(|ids| !ids.is_empty() && ids.into_iter().all(|id| id > 0))
        });
        if !valid_evidence {
            return MemoryVisibility::excluded(
                MemoryVisibilityClass::LegacyUnverified,
                MemoryVisibilityReason::ProvenanceMalformed,
            );
        }
        if row.source_candidate_id.is_some() && !row.candidate_has_proof {
            return MemoryVisibility::excluded(
                MemoryVisibilityClass::LegacyUnverified,
                MemoryVisibilityReason::ProvenanceMalformed,
            );
        }
        if row.evidence_event_ids.is_some() && !row.direct_evidence_resolves {
            return MemoryVisibility::excluded(
                MemoryVisibilityClass::LegacyUnverified,
                MemoryVisibilityReason::ProvenanceMalformed,
            );
        }
        let Some(confidence) = row.confidence else {
            return MemoryVisibility::excluded(
                MemoryVisibilityClass::LegacyUnverified,
                MemoryVisibilityReason::ConfidenceMissing,
            );
        };
        if !confidence.is_finite()
            || (confidence < CURRENT_CONFIDENCE_FLOOR
                && !row.summary_confidence_proof
                && !row.human_confirmation_proof)
        {
            return MemoryVisibility::excluded(
                MemoryVisibilityClass::LegacyUnverified,
                MemoryVisibilityReason::ConfidenceBelowFloor,
            );
        }
        if row.valid_from_epoch.is_none() {
            return MemoryVisibility::excluded(
                MemoryVisibilityClass::LegacyUnverified,
                MemoryVisibilityReason::ValidityStartMissing,
            );
        }
    }
    let mutable = matches!(
        row.memory_type.as_str(),
        "decision" | "architecture" | "preference"
    ) && row
        .topic_key
        .as_deref()
        .is_some_and(|key| !key.trim().is_empty());
    if !direct_user && mutable && (row.state_key_id.is_none() || !row.state_key_resolves) {
        return MemoryVisibility::excluded(
            MemoryVisibilityClass::LegacyUnverified,
            MemoryVisibilityReason::MutableStateIdentityMissing,
        );
    }
    MemoryVisibility {
        classification: MemoryVisibilityClass::Current,
        reason: MemoryVisibilityReason::CurrentEligible,
        current_context_eligible: true,
    }
}
#[cfg(test)]
mod tests;
