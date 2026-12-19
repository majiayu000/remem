use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};

use super::apply::ApplyOutcome;
use super::candidates::Cluster;
use super::constants::DREAM_NO_MERGE_REVIEW_SECS;

#[derive(Debug)]
pub(super) struct ClusterPlan {
    pub eligible: Vec<Cluster>,
    pub suppressed: usize,
    /// A repeatedly failing cluster must not starve its untried siblings.
    pub next_index: usize,
}

pub(super) fn load_cluster_plan(
    conn: &Connection,
    project: &str,
    clusters: Vec<Cluster>,
) -> Result<ClusterPlan> {
    let now = chrono::Utc::now().timestamp();
    let mut eligible = Vec::new();
    let mut suppressed = 0usize;
    let mut next_index = None;
    for cluster in clusters {
        match prior_decision(conn, project, &cluster)? {
            Some((decision, review))
                if matches!(decision.as_str(), "no_merge" | "defer")
                    && review.is_none_or(|epoch| epoch > now) =>
            {
                suppressed += 1;
                continue;
            }
            Some((decision, _)) if decision == "failed" => {}
            _ => {
                next_index.get_or_insert(eligible.len());
            }
        }
        eligible.push(cluster);
    }
    Ok(ClusterPlan {
        eligible,
        suppressed,
        next_index: next_index.unwrap_or(0),
    })
}

pub(super) fn record_no_merge(
    conn: &Connection,
    project: &str,
    cluster: &Cluster,
    reason: Option<&str>,
) -> Result<()> {
    let now = chrono::Utc::now().timestamp();
    upsert_decision(
        conn,
        project,
        cluster,
        "no_merge",
        reason.unwrap_or("no merge returned by dream"),
        Some(now + DREAM_NO_MERGE_REVIEW_SECS),
        None,
        None,
    )
}

pub(super) fn record_failed(
    conn: &Connection,
    project: &str,
    cluster: &Cluster,
    reason: &str,
) -> Result<()> {
    upsert_decision(conn, project, cluster, "failed", reason, None, None, None)
}

pub(super) fn record_merged(
    conn: &Connection,
    project: &str,
    cluster: &Cluster,
    outcome: ApplyOutcome,
) -> Result<()> {
    upsert_decision(
        conn,
        project,
        cluster,
        "merged",
        "dream consolidation merged cluster",
        None,
        Some(outcome.merged_id),
        Some(outcome.operation_id),
    )
}

pub(super) fn record_defer(
    conn: &Connection,
    project: &str,
    cluster: &Cluster,
    reason: Option<&str>,
    source_operation_id: i64,
) -> Result<()> {
    upsert_decision(
        conn,
        project,
        cluster,
        "defer",
        reason.unwrap_or("dream consolidation deferred unresolved conflict"),
        None,
        None,
        Some(source_operation_id),
    )
}

fn prior_decision(
    conn: &Connection,
    project: &str,
    cluster: &Cluster,
) -> Result<Option<(String, Option<i64>)>> {
    let Some(memory_type) = cluster_memory_type(cluster) else {
        return Ok(None);
    };
    let signature = cluster_signature(project, cluster);
    let row: Option<(String, Option<i64>)> = conn
        .query_row(
            "SELECT decision, next_review_epoch
             FROM dream_cluster_decisions
             WHERE project = ?1
               AND memory_type = ?2
               AND cluster_signature = ?3",
            params![project, memory_type, signature],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    Ok(row)
}

fn upsert_decision(
    conn: &Connection,
    project: &str,
    cluster: &Cluster,
    decision: &str,
    reason: &str,
    next_review_epoch: Option<i64>,
    source_memory_id: Option<i64>,
    source_operation_id: Option<i64>,
) -> Result<()> {
    let now = chrono::Utc::now().timestamp();
    let Some(memory_type) = cluster_memory_type(cluster) else {
        return Ok(());
    };
    let signature = cluster_signature(project, cluster);
    let member_ids_json = serde_json::to_string(&cluster_member_ids(cluster))?;
    conn.execute(
        "INSERT INTO dream_cluster_decisions
         (project, memory_type, cluster_signature, decision, reason, member_ids_json,
          cluster_size, next_review_epoch, source_memory_id, source_operation_id,
          created_at_epoch, updated_at_epoch, last_seen_epoch)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?11, ?11)
         ON CONFLICT(project, memory_type, cluster_signature)
         DO UPDATE SET
             decision = excluded.decision,
             reason = excluded.reason,
             member_ids_json = excluded.member_ids_json,
             cluster_size = excluded.cluster_size,
             next_review_epoch = excluded.next_review_epoch,
             source_memory_id = excluded.source_memory_id,
             source_operation_id = excluded.source_operation_id,
             updated_at_epoch = excluded.updated_at_epoch,
             last_seen_epoch = excluded.last_seen_epoch",
        params![
            project,
            memory_type,
            signature,
            decision,
            crate::db::truncate_str(reason, 1000),
            member_ids_json,
            cluster.members.len() as i64,
            next_review_epoch,
            source_memory_id,
            source_operation_id,
            now
        ],
    )?;
    Ok(())
}

fn cluster_memory_type(cluster: &Cluster) -> Option<&str> {
    cluster
        .members
        .first()
        .map(|member| member.memory_type.as_str())
}

pub(super) fn cluster_member_ids(cluster: &Cluster) -> Vec<i64> {
    let mut ids = cluster
        .members
        .iter()
        .map(|member| member.id)
        .collect::<Vec<_>>();
    ids.sort_unstable();
    ids
}

pub(super) fn cluster_signature(project: &str, cluster: &Cluster) -> String {
    let snapshots = cluster
        .members
        .iter()
        .map(|member| crate::dream::DreamClusterMemberSnapshot {
            id: member.id,
            version: member.version,
            updated_at_epoch: member.updated_at_epoch,
            topic_key: member.topic_key.clone(),
            title: member.title.clone(),
            content: member.content.clone(),
        })
        .collect::<Vec<_>>();
    crate::dream::cluster_signature_sha256(
        project,
        cluster_memory_type(cluster).unwrap_or("unknown"),
        &snapshots,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::tests_helper::setup_memory_schema;
    use rusqlite::Connection;

    fn member(id: i64, updated_at_epoch: i64) -> super::super::candidates::MemoryCandidate {
        super::super::candidates::MemoryCandidate {
            id,
            version: 1,
            topic_key: Some("shared-topic".to_string()),
            title: format!("title-{id}"),
            content: format!("content-{id}"),
            memory_type: "decision".to_string(),
            updated_at_epoch,
        }
    }

    fn cluster(updated_at_epoch: i64) -> Cluster {
        Cluster {
            members: vec![member(1, updated_at_epoch), member(2, updated_at_epoch)],
        }
    }

    fn setup_conn() -> Connection {
        let conn = Connection::open_in_memory().expect("in-memory db");
        setup_memory_schema(&conn);
        conn
    }

    #[test]
    fn bounded_claim_leaves_failures_eligible_but_prefers_untried_clusters() -> Result<()> {
        let conn = setup_conn();
        let project = "test-project";
        let failed = cluster(100);
        let untried = Cluster {
            members: vec![member(3, 100), member(4, 100)],
        };
        record_failed(&conn, project, &failed, "fixture failure")?;
        let plan = load_cluster_plan(&conn, project, vec![failed, untried])?;
        assert_eq!(plan.suppressed, 0);
        assert_eq!(plan.eligible.len(), 2);
        assert_eq!(plan.eligible[0].members[0].id, 1);
        assert_eq!(plan.eligible[plan.next_index].members[0].id, 3);
        let retry = load_cluster_plan(&conn, project, vec![cluster(100)])?;
        assert_eq!(retry.eligible[retry.next_index].members[0].id, 1);
        Ok(())
    }

    #[test]
    fn no_merge_decision_suppresses_unchanged_cluster_until_review_epoch() -> Result<()> {
        let conn = setup_conn();
        let project = "test-project";
        let cluster = cluster(100);

        record_no_merge(&conn, project, &cluster, Some("different decisions"))?;
        let plan = load_cluster_plan(&conn, project, vec![cluster])?;

        assert_eq!(plan.eligible.len(), 0);
        assert_eq!(plan.suppressed, 1);
        Ok(())
    }

    #[test]
    fn changed_cluster_signature_is_eligible_again() -> Result<()> {
        let conn = setup_conn();
        let project = "test-project";

        record_no_merge(&conn, project, &cluster(100), Some("different decisions"))?;
        let plan = load_cluster_plan(&conn, project, vec![cluster(200)])?;

        assert_eq!(plan.eligible.len(), 1);
        assert_eq!(plan.suppressed, 0);
        Ok(())
    }

    #[test]
    fn expired_no_merge_decision_is_eligible_again() -> Result<()> {
        let conn = setup_conn();
        let project = "test-project";
        let cluster = cluster(100);
        record_no_merge(&conn, project, &cluster, Some("different decisions"))?;
        conn.execute(
            "UPDATE dream_cluster_decisions SET next_review_epoch = 1",
            [],
        )?;

        let plan = load_cluster_plan(&conn, project, vec![cluster])?;

        assert_eq!(plan.eligible.len(), 1);
        assert_eq!(plan.suppressed, 0);
        Ok(())
    }
}
