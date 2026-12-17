use std::collections::BTreeSet;
use std::future::Future;

use anyhow::{bail, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};

use crate::db;
use crate::memory::graph_contract::{
    insert_graph_edge, GraphEdgeInput, GraphEdgeProvenance, GraphEdgeType, GraphNodeKind,
    GraphNodeRef,
};
use crate::memory::lifecycle::MemoryLifecycleOp;
use crate::memory::operation::{insert_operation_log, MemoryOperationInput, MemoryOperationPlan};

mod conflict_bridge;
mod parser;
pub(crate) mod review;
mod source;

#[cfg(test)]
#[path = "tests/replay_waiting.rs"]
mod replay_waiting_tests;

use parser::{parse_graph_candidates, parse_graph_defer_reason};
use source::{
    build_graph_candidate_prompt, graph_candidate_blocked_by_memory_candidates,
    graph_candidate_has_source_support, load_graph_observation_batch, GraphObservationBatch,
};

const GRAPH_CANDIDATE_SYSTEM: &str = "\
Generate governed graph candidates from extracted observations.
Return zero or more <graph_candidate> blocks.
Each block must include <type>edge</type>, <edge_type>, <from_ref>, <to_ref>,
<evidence_event_ids>, <risk_class>, <confidence>, and <reason>.
Use only edge candidates with edge_type mentions, touches_file, or conflicts.
Use only provided observations and evidence ids.
For conflicts, use only memory:<id> endpoints from provided memory_refs.
If there is no durable graph candidate, return exactly <no_graph_candidates reason=\"...\"/>.
If evidence is ambiguous or contradictory, return exactly <defer reason=\"...\"/>.
Do not invent files, entities, memories, evidence ids, or relationships.";

const AUTO_PROMOTE_MIN_CONFIDENCE: f64 = 0.85;
const REVIEW_APPROVAL_MIN_CONFIDENCE: f64 = 0.50;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum GraphCandidateResult {
    EmptyRange,
    NoCandidates,
    Deferred {
        reason: String,
    },
    Waiting {
        reason: String,
    },
    Written {
        candidates: usize,
        promoted: usize,
        pending_review: usize,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ParsedGraphCandidate {
    pub(crate) candidate_type: String,
    pub(crate) edge_type: String,
    pub(crate) from_ref: String,
    pub(crate) to_ref: String,
    pub(crate) evidence_event_ids: Vec<i64>,
    pub(crate) confidence: f64,
    pub(crate) risk_class: String,
    pub(crate) reason: String,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct GraphCandidatePersistSummary {
    candidates: usize,
    promoted: usize,
    pending_review: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TrustedGraphEdgeOutcome {
    pub(crate) edge_id: i64,
    pub(crate) operation_id: i64,
}

pub(crate) async fn process_graph_candidate_task(
    conn: &mut Connection,
    task: &db::ExtractionTask,
) -> Result<GraphCandidateResult> {
    let project = task.project.clone();
    let ai_profile = task.ai_profile.clone();
    process_with_graph_generator(conn, task, move |prompt| {
        let project = project.clone();
        let ai_profile = ai_profile.clone();
        async move {
            let profile = ai_profile.as_deref();
            crate::ai::call_ai(
                GRAPH_CANDIDATE_SYSTEM,
                &prompt,
                crate::ai::UsageContext {
                    project: Some(project.as_str()),
                    session_id: task.session_id.as_deref(),
                    operation: "graph_candidate",
                    host: profile.is_none().then_some(task.host.as_str()),
                    profile,
                },
            )
            .await
        }
    })
    .await
}

async fn process_with_graph_generator<F, Fut>(
    conn: &mut Connection,
    task: &db::ExtractionTask,
    generate: F,
) -> Result<GraphCandidateResult>
where
    F: FnOnce(String) -> Fut,
    Fut: Future<Output = Result<String>>,
{
    let Some(batch) = load_graph_observation_batch(conn, task)? else {
        return Ok(GraphCandidateResult::EmptyRange);
    };
    if let Some(reason) = graph_candidate_blocked_by_memory_candidates(conn, task, &batch)? {
        return Ok(GraphCandidateResult::Waiting { reason });
    }

    let prompt = build_graph_candidate_prompt(task, &batch);
    let response = generate(prompt).await?;
    let candidates = parse_graph_candidates(&response)
        .map_err(|error| db::model_output_error(task.task_kind, error))?;
    if candidates.is_empty() {
        if let Some(reason) = parse_graph_defer_reason(&response) {
            return Ok(GraphCandidateResult::Deferred { reason });
        }
        if response.contains("<no_graph_candidates") {
            return Ok(GraphCandidateResult::NoCandidates);
        }
        return Err(db::model_output_error(
            task.task_kind,
            anyhow::anyhow!("malformed graph_candidate output: no candidates parsed"),
        ));
    }

    let result = persist_graph_candidates(conn, task, &batch, &candidates)?;
    crate::log::info(
        "graph-candidate",
        &format!(
            "session={} range={}..{} candidates={} promoted={} pending_review={}",
            task.session_id.as_deref().unwrap_or("<unknown>"),
            batch.from_event_id,
            batch.to_event_id,
            result.candidates,
            result.promoted,
            result.pending_review
        ),
    );
    Ok(GraphCandidateResult::Written {
        candidates: result.candidates,
        promoted: result.promoted,
        pending_review: result.pending_review,
    })
}

fn persist_graph_candidates(
    conn: &mut Connection,
    task: &db::ExtractionTask,
    batch: &GraphObservationBatch,
    candidates: &[ParsedGraphCandidate],
) -> Result<GraphCandidatePersistSummary> {
    let allowed_evidence = batch
        .evidence_event_ids
        .iter()
        .copied()
        .collect::<BTreeSet<_>>();
    let prompt_memory_ref_ids = batch.prompt_memory_ref_ids();
    let prompt_memory_ref_ids_json = serde_json::to_string(&prompt_memory_ref_ids)?;
    let tx = conn.transaction()?;
    let mut summary = GraphCandidatePersistSummary::default();
    for candidate in candidates {
        let candidate = canonicalize_graph_candidate(candidate)?;
        ensure_candidate_evidence(&candidate, &allowed_evidence)?;
        ensure_graph_conflict_prompt_refs(&candidate, Some(&prompt_memory_ref_ids))?;
        let evidence_json = serde_json::to_string(&candidate.evidence_event_ids)?;
        if let Some(existing_id) =
            find_graph_candidate(&tx, task.project_id, &candidate, &evidence_json)?
        {
            update_graph_candidate_prompt_memory_refs(
                &tx,
                existing_id,
                &prompt_memory_ref_ids_json,
            )?;
            continue;
        }

        let now = chrono::Utc::now().timestamp();
        tx.execute(
            "INSERT INTO graph_candidates
             (project_id, source_project, candidate_type, edge_type, from_ref, to_ref,
              evidence_event_ids, prompt_memory_ref_ids, confidence, risk_class, reason, review_status,
              created_at_epoch, updated_at_epoch)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11,
                     'pending_review', ?12, ?12)",
            params![
                task.project_id,
                task.project,
                candidate.candidate_type,
                candidate.edge_type,
                candidate.from_ref,
                candidate.to_ref,
                evidence_json,
                prompt_memory_ref_ids_json,
                candidate.confidence,
                candidate.risk_class,
                candidate.reason,
                now
            ],
        )?;
        let candidate_id = tx.last_insert_rowid();
        summary.candidates += 1;

        let source_supported = graph_candidate_has_source_support(&candidate, batch);
        let trusted_refs_valid =
            graph_candidate_has_trusted_refs(&tx, &task.project, task.project_id, &candidate)?;
        if graph_should_auto_promote(&candidate) && source_supported && trusted_refs_valid {
            let outcome = insert_trusted_graph_edge(
                &tx,
                &task.project,
                task.project_id,
                candidate_id,
                &candidate,
                Some(&prompt_memory_ref_ids),
                "graph_candidate",
            )?;
            mark_candidate_promoted(&tx, candidate_id, "auto_promoted", &outcome)?;
            summary.promoted += 1;
        } else {
            crate::log::warn(
                "graph-candidate",
                &format!(
                    "candidate routed to pending_review: id={} type={} edge={} risk={} confidence={:.2} reason={}",
                    candidate_id,
                    candidate.candidate_type,
                    candidate.edge_type,
                    candidate.risk_class,
                    candidate.confidence,
                    graph_auto_promote_block_reason(&candidate, source_supported, trusted_refs_valid)
                ),
            );
            summary.pending_review += 1;
        }
    }
    tx.commit()?;
    Ok(summary)
}

fn canonicalize_graph_candidate(candidate: &ParsedGraphCandidate) -> Result<ParsedGraphCandidate> {
    let mut candidate = candidate.clone();
    if candidate.edge_type != "conflicts" {
        return Ok(candidate);
    }
    let Some(from_id) = parse_memory_ref_id(&candidate.from_ref)? else {
        return Ok(candidate);
    };
    let Some(to_id) = parse_memory_ref_id(&candidate.to_ref)? else {
        return Ok(candidate);
    };
    let (from_id, to_id) = if from_id <= to_id {
        (from_id, to_id)
    } else {
        (to_id, from_id)
    };
    candidate.from_ref = format!("memory:{from_id}");
    candidate.to_ref = format!("memory:{to_id}");
    Ok(candidate)
}

fn ensure_candidate_evidence(
    candidate: &ParsedGraphCandidate,
    allowed_evidence: &BTreeSet<i64>,
) -> Result<()> {
    if candidate.evidence_event_ids.is_empty() {
        bail!("malformed graph_candidate output: missing evidence_event_ids");
    }
    for event_id in &candidate.evidence_event_ids {
        if !allowed_evidence.contains(event_id) {
            bail!("graph_candidate references evidence event id outside batch: {event_id}");
        }
    }
    Ok(())
}

fn find_graph_candidate(
    conn: &Connection,
    project_id: i64,
    candidate: &ParsedGraphCandidate,
    evidence_json: &str,
) -> Result<Option<i64>> {
    conn.query_row(
        "SELECT id FROM graph_candidates
             WHERE project_id = ?1
               AND candidate_type = ?2
               AND edge_type = ?3
               AND from_ref = ?4
               AND to_ref = ?5
               AND evidence_event_ids = ?6
             LIMIT 1",
        params![
            project_id,
            candidate.candidate_type,
            candidate.edge_type,
            candidate.from_ref,
            candidate.to_ref,
            evidence_json
        ],
        |row| row.get(0),
    )
    .optional()
    .map_err(Into::into)
}

fn update_graph_candidate_prompt_memory_refs(
    conn: &Connection,
    candidate_id: i64,
    prompt_memory_ref_ids_json: &str,
) -> Result<()> {
    let now = chrono::Utc::now().timestamp();
    conn.execute(
        "UPDATE graph_candidates
         SET prompt_memory_ref_ids = ?1,
             updated_at_epoch = ?2
         WHERE id = ?3
           AND prompt_memory_ref_ids IS NULL",
        params![prompt_memory_ref_ids_json, now, candidate_id],
    )?;
    Ok(())
}

pub(crate) fn insert_trusted_graph_edge(
    conn: &Connection,
    source_project: &str,
    project_id: i64,
    candidate_id: i64,
    candidate: &ParsedGraphCandidate,
    prompt_memory_ref_ids: Option<&[i64]>,
    actor: &str,
) -> Result<TrustedGraphEdgeOutcome> {
    ensure_review_threshold(candidate)?;
    ensure_graph_conflict_prompt_refs(candidate, prompt_memory_ref_ids)?;
    ensure_trusted_graph_refs(conn, source_project, project_id, candidate)?;
    let conflict_bridge = conflict_bridge::build_memory_conflict_bridge(
        conn,
        source_project,
        candidate,
        prompt_memory_ref_ids,
    )?;
    let operation_input = conflict_bridge.as_ref().map_or_else(
        || MemoryOperationInput {
            source: "graph_candidate".to_string(),
            actor: actor.to_string(),
            source_project: source_project.to_string(),
            owner_scope: "repo".to_string(),
            owner_key: source_project.to_string(),
            memory_type: "graph_edge".to_string(),
            topic_key: Some(candidate.edge_type.clone()),
            state_key: None,
            source_candidate_id: Some(candidate_id),
            confidence: Some(candidate.confidence),
        },
        |bridge| bridge.operation_input(source_project, candidate_id, candidate, actor),
    );
    let operation_plan = match &conflict_bridge {
        Some(bridge) => MemoryOperationPlan::new(
            MemoryLifecycleOp::Conflict,
            bridge.state_key.clone(),
            "graph conflict candidate promoted to trusted memory conflict edge",
        )
        .with_conflicting_ids(bridge.ids.clone()),
        None => MemoryOperationPlan::new(
            MemoryLifecycleOp::Add,
            None,
            "graph candidate promoted to trusted graph edge",
        ),
    };
    let operation_id = insert_operation_log(conn, &operation_input, &operation_plan, None)?;
    let edge_input = trusted_graph_edge_input(
        conn,
        source_project,
        project_id,
        candidate_id,
        operation_id,
        candidate,
    )?;
    let edge_id = insert_graph_edge(conn, &edge_input)?;
    if let Some(bridge) = conflict_bridge {
        bridge.insert_memory_edges(conn, operation_id, candidate)?;
    }
    Ok(TrustedGraphEdgeOutcome {
        edge_id,
        operation_id,
    })
}

pub(crate) fn mark_candidate_promoted(
    conn: &Connection,
    candidate_id: i64,
    status: &str,
    outcome: &TrustedGraphEdgeOutcome,
) -> Result<()> {
    let now = chrono::Utc::now().timestamp();
    let updated = conn.execute(
        "UPDATE graph_candidates
         SET review_status = ?1,
             promoted_edge_id = ?2,
             source_operation_id = ?3,
             updated_at_epoch = ?4
         WHERE id = ?5
           AND review_status IN ('pending_review', 'deferred')",
        params![
            status,
            outcome.edge_id,
            outcome.operation_id,
            now,
            candidate_id
        ],
    )?;
    if updated == 0 {
        bail!(
            "graph candidate {candidate_id} is no longer reviewable, expected pending_review or deferred"
        );
    }
    Ok(())
}

fn graph_should_auto_promote(candidate: &ParsedGraphCandidate) -> bool {
    candidate.candidate_type == "edge"
        && matches!(candidate.edge_type.as_str(), "mentions" | "touches_file")
        && candidate.risk_class == "low"
        && candidate.confidence >= AUTO_PROMOTE_MIN_CONFIDENCE
        && !candidate.evidence_event_ids.is_empty()
        && (candidate.edge_type != "touches_file" || candidate.to_ref.starts_with("file:"))
}

fn ensure_review_threshold(candidate: &ParsedGraphCandidate) -> Result<()> {
    if candidate.evidence_event_ids.is_empty() {
        bail!("graph candidate approval requires explicit evidence_event_ids");
    }
    if candidate.confidence < REVIEW_APPROVAL_MIN_CONFIDENCE {
        bail!(
            "graph candidate confidence {:.2} is below review threshold {:.2}",
            candidate.confidence,
            REVIEW_APPROVAL_MIN_CONFIDENCE
        );
    }
    Ok(())
}

fn ensure_graph_conflict_prompt_refs(
    candidate: &ParsedGraphCandidate,
    prompt_memory_ref_ids: Option<&[i64]>,
) -> Result<()> {
    if candidate.edge_type != "conflicts" {
        return Ok(());
    }
    let Some(from_id) = parse_memory_ref_id(&candidate.from_ref)? else {
        bail!("graph conflict candidates must use memory:* endpoints");
    };
    let Some(to_id) = parse_memory_ref_id(&candidate.to_ref)? else {
        bail!("graph conflict candidates must use memory:* endpoints");
    };
    let Some(prompt_memory_ref_ids) = prompt_memory_ref_ids else {
        bail!("graph conflict candidates require persisted prompt memory_refs");
    };
    if !prompt_memory_ref_ids.contains(&from_id) || !prompt_memory_ref_ids.contains(&to_id) {
        bail!("graph conflict candidate references memory outside provided memory_refs");
    }
    Ok(())
}

fn graph_candidate_has_trusted_refs(
    conn: &Connection,
    source_project: &str,
    project_id: i64,
    candidate: &ParsedGraphCandidate,
) -> Result<bool> {
    Ok(candidate_refs_resolve(conn, source_project, project_id, candidate).is_ok())
}

fn ensure_trusted_graph_refs(
    conn: &Connection,
    source_project: &str,
    project_id: i64,
    candidate: &ParsedGraphCandidate,
) -> Result<()> {
    candidate_refs_resolve(conn, source_project, project_id, candidate)?;
    Ok(())
}

fn trusted_graph_edge_input<'a>(
    conn: &Connection,
    source_project: &str,
    project_id: i64,
    candidate_id: i64,
    operation_id: i64,
    candidate: &'a ParsedGraphCandidate,
) -> Result<GraphEdgeInput<'a>> {
    let edge_type = parse_trusted_graph_edge_type(&candidate.edge_type)?;
    let from_node = graph_node_ref(conn, source_project, project_id, &candidate.from_ref)?;
    let to_node = graph_node_ref(conn, source_project, project_id, &candidate.to_ref)?;
    Ok(GraphEdgeInput {
        edge_type,
        from_node,
        to_node,
        provenance: GraphEdgeProvenance {
            source_event_ids: &candidate.evidence_event_ids,
            source_candidate_id: Some(candidate_id),
            source_operation_id: Some(operation_id),
            confidence: Some(candidate.confidence),
            reason: Some(&candidate.reason),
        },
        valid_from_epoch: None,
        valid_to_epoch: None,
    })
}

fn candidate_refs_resolve(
    conn: &Connection,
    source_project: &str,
    project_id: i64,
    candidate: &ParsedGraphCandidate,
) -> Result<bool> {
    let edge_type = parse_trusted_graph_edge_type(&candidate.edge_type)?;
    let from_kind = candidate_ref_kind(
        conn,
        source_project,
        project_id,
        candidate,
        &candidate.from_ref,
    )?;
    let to_kind = candidate_ref_kind(
        conn,
        source_project,
        project_id,
        candidate,
        &candidate.to_ref,
    )?;
    if !edge_type.allows_endpoints(from_kind, to_kind) {
        bail!(
            "graph edge type {} does not allow {} to {} endpoints",
            edge_type.as_str(),
            from_kind.as_str(),
            to_kind.as_str()
        );
    }
    Ok(true)
}

fn candidate_ref_kind(
    conn: &Connection,
    source_project: &str,
    _project_id: i64,
    candidate: &ParsedGraphCandidate,
    reference: &str,
) -> Result<GraphNodeKind> {
    if let Some(memory_id) = parse_memory_ref_id(reference)? {
        if active_repo_memory_exists(conn, source_project, memory_id)? {
            return Ok(GraphNodeKind::Memory);
        }
        bail!(
            "graph candidate ref {reference} does not resolve to an active memory in {source_project}"
        );
    }
    if let Some(episode_id) = parse_episode_ref_id(reference)? {
        ensure_episode_ref_is_cited(conn, candidate, reference, episode_id)?;
        return Ok(GraphNodeKind::Episode);
    }
    if let Some(entity_name) = reference.strip_prefix("entity:") {
        resolve_entity_ref(conn, entity_name.trim())?;
        return Ok(GraphNodeKind::Entity);
    }
    if let Some(path) = reference.strip_prefix("file:") {
        if path.trim_start_matches("./").trim().is_empty() {
            bail!("graph file ref must not be empty");
        }
        return Ok(GraphNodeKind::File);
    }
    bail!("graph candidate ref {reference} is not supported by the typed graph contract")
}

fn parse_trusted_graph_edge_type(edge_type: &str) -> Result<GraphEdgeType> {
    match edge_type {
        "conflicts" => Ok(GraphEdgeType::Conflicts),
        "mentions" => Ok(GraphEdgeType::Mentions),
        "touches_file" => Ok(GraphEdgeType::TouchesFile),
        other => bail!("graph edge type {other} is not supported by the typed graph contract"),
    }
}

fn graph_node_ref(
    conn: &Connection,
    source_project: &str,
    project_id: i64,
    reference: &str,
) -> Result<GraphNodeRef> {
    if let Some(memory_id) = parse_memory_ref_id(reference)? {
        if !active_repo_memory_exists(conn, source_project, memory_id)? {
            bail!(
                "graph candidate ref {reference} does not resolve to an active memory in {source_project}"
            );
        }
        return GraphNodeRef::memory(memory_id);
    }
    if let Some(episode_id) = parse_episode_ref_id(reference)? {
        ensure_episode_ref_exists(conn, reference, episode_id)?;
        return GraphNodeRef::episode(episode_id);
    }
    if let Some(entity_name) = reference.strip_prefix("entity:") {
        let entity_id = resolve_entity_ref(conn, entity_name.trim())?;
        return GraphNodeRef::entity(entity_id);
    }
    if let Some(path) = reference.strip_prefix("file:") {
        let file_id = ensure_graph_file_node(conn, project_id, source_project, path.trim())?;
        return GraphNodeRef::file(file_id);
    }
    bail!("graph candidate ref {reference} is not supported by the typed graph contract")
}

fn resolve_entity_ref(conn: &Connection, entity_name: &str) -> Result<i64> {
    if entity_name.is_empty() {
        bail!("graph entity ref must not be empty");
    }
    let entity_id = conn
        .query_row(
            "SELECT id FROM entities WHERE lower(canonical_name) = lower(?1) LIMIT 1",
            [entity_name],
            |row| row.get(0),
        )
        .optional()?;
    entity_id.with_context(|| format!("graph entity ref entity:{entity_name} does not exist"))
}

fn ensure_graph_file_node(
    conn: &Connection,
    project_id: i64,
    source_project: &str,
    path: &str,
) -> Result<i64> {
    let normalized_path = path.trim_start_matches("./").trim();
    if normalized_path.is_empty() {
        bail!("graph file ref must not be empty");
    }
    let now = chrono::Utc::now().timestamp();
    conn.execute(
        "INSERT INTO graph_file_nodes
         (project_id, source_project, path, created_at_epoch, updated_at_epoch)
         VALUES (?1, ?2, ?3, ?4, ?4)
         ON CONFLICT(project_id, path) DO UPDATE
         SET source_project = excluded.source_project,
             updated_at_epoch = excluded.updated_at_epoch",
        params![project_id, source_project, normalized_path, now],
    )?;
    conn.query_row(
        "SELECT id FROM graph_file_nodes WHERE project_id = ?1 AND path = ?2",
        params![project_id, normalized_path],
        |row| row.get(0),
    )
    .context("load graph file node")
}

fn parse_memory_ref_id(reference: &str) -> Result<Option<i64>> {
    let Some(raw_id) = reference.strip_prefix("memory:") else {
        return Ok(None);
    };
    let memory_id = raw_id
        .trim()
        .parse::<i64>()
        .with_context(|| format!("graph candidate ref {reference} is not a numeric memory id"))?;
    if memory_id <= 0 {
        bail!("graph candidate ref {reference} must use a positive memory id");
    }
    Ok(Some(memory_id))
}

fn parse_episode_ref_id(reference: &str) -> Result<Option<i64>> {
    let Some(raw_id) = reference.strip_prefix("episode:") else {
        return Ok(None);
    };
    let episode_id = raw_id
        .trim()
        .parse::<i64>()
        .with_context(|| format!("graph candidate ref {reference} is not a numeric episode id"))?;
    if episode_id <= 0 {
        bail!("graph candidate ref {reference} must use a positive episode id");
    }
    Ok(Some(episode_id))
}

fn ensure_episode_ref_is_cited(
    conn: &Connection,
    candidate: &ParsedGraphCandidate,
    reference: &str,
    episode_id: i64,
) -> Result<()> {
    if !candidate.evidence_event_ids.contains(&episode_id) {
        bail!("graph candidate ref {reference} must be listed in evidence_event_ids");
    }
    ensure_episode_ref_exists(conn, reference, episode_id)
}

fn ensure_episode_ref_exists(conn: &Connection, reference: &str, episode_id: i64) -> Result<()> {
    let exists = conn
        .query_row(
            "SELECT 1 FROM captured_events WHERE id = ?1 LIMIT 1",
            [episode_id],
            |_| Ok(()),
        )
        .optional()?
        .is_some();
    if !exists {
        bail!("graph candidate ref {reference} does not resolve to a captured event");
    }
    Ok(())
}

fn active_repo_memory_exists(
    conn: &Connection,
    source_project: &str,
    memory_id: i64,
) -> Result<bool> {
    let current_filter =
        crate::memory::memory_current_filter_sql("status", "expires_at_epoch", false);
    conn.query_row(
        &format!(
            "SELECT 1
         FROM memories
         WHERE id = ?1
           AND {current_filter}
           AND (
                (owner_scope = 'repo' AND owner_key = ?2)
                OR target_project = ?2
                OR (
                    owner_scope IS NULL
                    AND project = ?2
                    AND COALESCE(scope, 'project') != 'global'
                )
           )
         LIMIT 1"
        ),
        params![memory_id, source_project],
        |_| Ok(()),
    )
    .optional()
    .map(|row| row.is_some())
    .map_err(Into::into)
}

fn graph_auto_promote_block_reason(
    candidate: &ParsedGraphCandidate,
    source_supported: bool,
    trusted_refs_valid: bool,
) -> &'static str {
    if candidate.candidate_type != "edge" {
        return "candidate_type_requires_review";
    }
    if !matches!(candidate.edge_type.as_str(), "mentions" | "touches_file") {
        return "edge_type_requires_review";
    }
    if candidate.risk_class != "low" {
        return "risk_class_not_low";
    }
    if candidate.confidence < AUTO_PROMOTE_MIN_CONFIDENCE {
        return "confidence_below_threshold";
    }
    if candidate.evidence_event_ids.is_empty() {
        return "missing_evidence_ids";
    }
    if candidate.edge_type == "touches_file" && !candidate.to_ref.starts_with("file:") {
        return "touches_file_target_not_file_ref";
    }
    if !source_supported {
        return "source_observation_missing_ref_support";
    }
    if !trusted_refs_valid {
        return "trusted_ref_unresolved";
    }
    "unknown"
}

#[cfg(test)]
mod tests;
