use std::ops::AsyncFnMut;

use anyhow::Result;
use tokio::time::Duration;

use crate::db;
use crate::memory_candidate::MemoryCandidateResult;

tokio::task_local! {
    static EXACT_REPLAY_TASK: ();
}

const DEPENDENCY_WAIT_RETRY_SECS: i64 = 300;

mod diagnostics;

#[cfg(test)]
mod bounded_tests;

#[derive(Debug, PartialEq, Eq)]
enum ExtractionTaskOutcome {
    Deferred(String),
    // to_event_id is the highest event id actually covered by processing;
    // None means the full claim-time watermark range was covered.
    Done { to_event_id: Option<i64> },
    Waiting(String),
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ExtractionStep {
    Idle,
    DependencyWait,
    WorkItem,
}

pub(crate) async fn run_next(
    conn: &mut rusqlite::Connection,
    lease_owner: &str,
    lease_secs: i64,
    timeout_secs: u64,
    include_graph: bool,
) -> Result<ExtractionStep> {
    let Some(mut task) =
        db::claim_next_extraction_task_with_graph(conn, lease_owner, lease_secs, include_graph)?
    else {
        return Ok(ExtractionStep::Idle);
    };

    crate::log::info(
        "worker",
        &format!(
            "claimed extraction id={} kind={} project={} attempt={}/{}",
            task.id,
            task.task_kind.as_str(),
            task.project,
            task.attempts + 1,
            db::EXTRACTION_TASK_MAX_ATTEMPTS
        ),
    );

    let timed = tokio::time::timeout(
        Duration::from_secs(timeout_secs),
        process_extraction_task(conn, &mut task),
    )
    .await;
    match timed {
        Ok(Ok(ExtractionTaskOutcome::Done { to_event_id })) => {
            db::mark_extraction_task_done(
                conn,
                task.id,
                lease_owner,
                completed_boundary(&task, to_event_id)?,
            )?;
            crate::log::info("worker", &format!("done extraction id={}", task.id));
        }
        Ok(Ok(ExtractionTaskOutcome::Deferred(msg))) => {
            let backoff = retry_backoff_secs(task.attempts);
            db::defer_claimed_extraction_task(conn, &task, lease_owner, &msg, backoff)?;
            diagnostics::log_failure_transition(conn, task.id, &msg)?;
        }
        Ok(Ok(ExtractionTaskOutcome::Waiting(msg))) => {
            db::wait_extraction_task(conn, task.id, lease_owner, &msg, DEPENDENCY_WAIT_RETRY_SECS)?;
            crate::log::warn(
                "worker",
                &format!(
                    "extraction id={} waiting: {} (recheck in {}s)",
                    task.id,
                    crate::db::truncate_str(&msg, 300),
                    DEPENDENCY_WAIT_RETRY_SECS
                ),
            );
            return Ok(ExtractionStep::DependencyWait);
        }
        Ok(Err(e)) => {
            let msg = e.to_string();
            let backoff = retry_backoff_secs(task.attempts);
            db::mark_claimed_extraction_task_error_or_retry(conn, &task, lease_owner, &e, backoff)?;
            diagnostics::log_failure_transition(conn, task.id, &msg)?;
        }
        Err(_) => {
            let msg = format!("extraction task timed out after {}s", timeout_secs);
            let backoff = retry_backoff_secs(task.attempts);
            db::mark_claimed_extraction_task_failed_or_retry(
                conn,
                &task,
                lease_owner,
                &msg,
                backoff,
            )?;
            diagnostics::log_failure_transition(conn, task.id, &msg)?;
        }
    }

    Ok(ExtractionStep::WorkItem)
}

pub(crate) async fn run_claimed_exact(
    task: db::ExtractionTask,
    profile: &crate::runtime_config::ResolvedMemoryAiProfile,
    lease_owner: &str,
    timeout_secs: u64,
) -> Result<()> {
    let mut conn = db::open_db()?;
    let mut tasks = match db::load_claimed_exact_replay_family(&conn, task.id, lease_owner) {
        Ok(tasks) => tasks,
        Err(error) => {
            return archive_exact_outcome_with_class(
                &task,
                lease_owner,
                &format!("exact replay family validation failed: {error}"),
                db::classify_failure_error(&error),
            )
        }
    };
    for member in &mut tasks {
        member.ai_profile = Some(profile.profile_name.clone());
    }
    crate::log::info(
        "worker",
        &format!(
            "claimed exact extraction id={} range_id={} kind={} project={} profile={} members={}",
            task.id,
            task.replay_range_id
                .map(|id| id.to_string())
                .unwrap_or_else(|| "<none>".to_string()),
            task.task_kind.as_str(),
            task.project,
            profile.profile_name,
            tasks.len()
        ),
    );

    let mut active = 0;
    let process = crate::ai::with_resolved_profile(
        profile.clone(),
        EXACT_REPLAY_TASK.scope(
            (),
            process_exact_family_with(
                &mut tasks,
                &mut active,
                async |task| process_extraction_task(&mut conn, task).await,
                |task, end| {
                    db::checkpoint_claimed_extraction_task_chunk(
                        &db::open_db()?,
                        task,
                        lease_owner,
                        end,
                    )
                },
                || db::finish_claimed_exact_replay_family(&db::open_db()?, task.id, lease_owner),
            ),
        ),
    );
    let timed = tokio::time::timeout(Duration::from_secs(timeout_secs), process).await;
    drop(conn);
    match timed {
        Ok(Ok(ExtractionTaskOutcome::Done { .. })) => {
            crate::log::info(
                "worker",
                &format!(
                    "done exact extraction family id={} profile={} members={}",
                    task.id,
                    profile.profile_name,
                    tasks.len()
                ),
            );
            Ok(())
        }
        Ok(Ok(ExtractionTaskOutcome::Deferred(reason))) => archive_exact_outcome(
            &tasks[active],
            lease_owner,
            &format!("exact replay deferred: {reason}"),
        ),
        Ok(Ok(ExtractionTaskOutcome::Waiting(reason))) => archive_exact_outcome(
            &tasks[active],
            lease_owner,
            &format!("exact replay waiting: {reason}"),
        ),
        Ok(Err(error)) => archive_exact_outcome_with_class(
            &tasks[active],
            lease_owner,
            &format!("exact replay failed: {error}"),
            db::classify_failure_error(&error),
        ),
        Err(_) => archive_exact_outcome(
            &tasks[active],
            lease_owner,
            &format!("exact replay timed out after {timeout_secs}s"),
        ),
    }
}

pub(crate) fn exact_replay_task_active() -> bool {
    EXACT_REPLAY_TASK.try_with(|()| ()).is_ok()
}

fn archive_exact_outcome(task: &db::ExtractionTask, lease_owner: &str, error: &str) -> Result<()> {
    archive_exact_outcome_with_class(task, lease_owner, error, db::classify_failure(error))
}

fn archive_exact_outcome_with_class(
    task: &db::ExtractionTask,
    lease_owner: &str,
    error: &str,
    failure_class: db::FailureClass,
) -> Result<()> {
    let conn = db::open_db()?;
    let error =
        if task.cursor_event_id.is_some() && task.cursor_event_id == task.high_watermark_event_id {
            format!(
                "task={} checkpointed_through={}; family completion failed: {error}",
                task.id,
                task.cursor_event_id.unwrap_or(0)
            )
        } else {
            format!(
                "attempted_task={} attempted_events={}..{}: {error}",
                task.id,
                task.cursor_event_id.unwrap_or(0) + 1,
                task.high_watermark_event_id.unwrap_or(0)
            )
        };
    db::archive_claimed_exact_replay_task_with_class(
        &conn,
        task.id,
        lease_owner,
        &error,
        failure_class,
    )?;
    crate::log::error(
        "worker",
        &format!(
            "exact extraction archived id={} range_id={} error={}",
            task.id,
            task.replay_range_id
                .map(|id| id.to_string())
                .unwrap_or_else(|| "<none>".to_string()),
            crate::db::truncate_str(&error, 300)
        ),
    );
    anyhow::bail!("{error}")
}

// The claim has already committed. Reuse its connection without holding a
// transaction while waiting on a provider or opening the store again per task.
async fn process_extraction_task(
    conn: &mut rusqlite::Connection,
    task: &mut db::ExtractionTask,
) -> Result<ExtractionTaskOutcome> {
    match task.task_kind {
        db::ExtractionTaskKind::CapturedGitLink => {
            crate::captured_git::link_task_range(conn, task)?;
            Ok(ExtractionTaskOutcome::Done { to_event_id: None })
        }
        db::ExtractionTaskKind::SessionRollup => {
            crate::session_rollup::process(conn, task).await?;
            Ok(ExtractionTaskOutcome::Done { to_event_id: None })
        }
        db::ExtractionTaskKind::ObservationExtract => {
            crate::observation_extract::process(conn, task).await?;
            Ok(ExtractionTaskOutcome::Done { to_event_id: None })
        }
        db::ExtractionTaskKind::MemoryCandidate => {
            let result = crate::memory_candidate::process(conn, task).await?;
            Ok(memory_candidate_task_outcome(result))
        }
        db::ExtractionTaskKind::UserContextCandidate => {
            let result = crate::user_context::extraction::process(conn, task).await?;
            Ok(user_context_candidate_task_outcome(result))
        }
        db::ExtractionTaskKind::GraphCandidate => {
            let result = crate::graph_candidate::process_graph_candidate_task(conn, task).await?;
            Ok(graph_candidate_task_outcome(result))
        }
        _ => Ok(ExtractionTaskOutcome::Deferred(format!(
            "extraction task kind '{}' is not implemented",
            task.task_kind.as_str()
        ))),
    }
}

fn completed_boundary(task: &db::ExtractionTask, completed: Option<i64>) -> Result<Option<i64>> {
    let completed = completed.or(task.high_watermark_event_id);
    anyhow::ensure!(
        completed.is_none_or(
            |end| task.high_watermark_event_id.is_some_and(|high| end <= high)
                && end >= task.cursor_event_id.unwrap_or(0)
        ),
        "extraction completion exceeds its attempted evidence range"
    );
    Ok(completed)
}

async fn process_exact_family_with(
    tasks: &mut [db::ExtractionTask],
    active: &mut usize,
    mut process: impl AsyncFnMut(&mut db::ExtractionTask) -> Result<ExtractionTaskOutcome>,
    mut checkpoint: impl FnMut(&db::ExtractionTask, i64) -> Result<()>,
    mut finish: impl FnMut() -> Result<()>,
) -> Result<ExtractionTaskOutcome> {
    for (index, task) in tasks.iter_mut().enumerate() {
        *active = index;
        let outcome = process_exact_chunks_with(task, &mut process, &mut checkpoint).await?;
        let ExtractionTaskOutcome::Done { to_event_id } = outcome else {
            return Ok(outcome);
        };
        let end = completed_boundary(task, to_event_id)?
            .ok_or_else(|| anyhow::anyhow!("exact replay member has no evidence target"))?;
        if task.cursor_event_id != Some(end) {
            checkpoint(task, end)?;
            task.cursor_event_id = Some(end);
            task.attempts = 0;
        }
    }
    finish()?;
    Ok(ExtractionTaskOutcome::Done { to_event_id: None })
}

// One future covers the entire exact attempt. Its caller owns the sole timeout,
// profile and lease; each committed checkpoint lets explicit recovery resume.
async fn process_exact_chunks_with(
    task: &mut db::ExtractionTask,
    mut process: impl AsyncFnMut(&mut db::ExtractionTask) -> Result<ExtractionTaskOutcome>,
    mut checkpoint: impl FnMut(&db::ExtractionTask, i64) -> Result<()>,
) -> Result<ExtractionTaskOutcome> {
    let target = task.high_watermark_event_id;
    loop {
        task.high_watermark_event_id = target;
        if target.is_some_and(|high| task.cursor_event_id == Some(high)) {
            return Ok(ExtractionTaskOutcome::Done {
                to_event_id: target,
            });
        }
        let outcome = process(task).await?;
        let ExtractionTaskOutcome::Done { to_event_id } = outcome else {
            return Ok(outcome);
        };
        let completed = completed_boundary(task, to_event_id)?;
        if completed == target {
            return Ok(ExtractionTaskOutcome::Done {
                to_event_id: completed,
            });
        }
        let end =
            completed.ok_or_else(|| anyhow::anyhow!("exact replay made no evidence progress"))?;
        anyhow::ensure!(
            end > task.cursor_event_id.unwrap_or(0),
            "exact replay made no evidence progress"
        );
        checkpoint(task, end)?;
        task.cursor_event_id = Some(end);
        task.attempts = 0;
    }
}

fn memory_candidate_task_outcome(result: MemoryCandidateResult) -> ExtractionTaskOutcome {
    match result {
        MemoryCandidateResult::Deferred { reason } => {
            crate::log::warn(
                "worker",
                &format!(
                    "memory candidate extraction deferred by model: {}",
                    crate::db::truncate_str(&reason, 300)
                ),
            );
            ExtractionTaskOutcome::Deferred(reason)
        }
        MemoryCandidateResult::Written { to_event_id, .. } => ExtractionTaskOutcome::Done {
            to_event_id: Some(to_event_id),
        },
        _ => ExtractionTaskOutcome::Done { to_event_id: None },
    }
}

fn graph_candidate_task_outcome(
    result: crate::graph_candidate::GraphCandidateResult,
) -> ExtractionTaskOutcome {
    match result {
        crate::graph_candidate::GraphCandidateResult::Deferred { reason } => {
            crate::log::warn(
                "worker",
                &format!(
                    "graph candidate extraction deferred by model: {}",
                    crate::db::truncate_str(&reason, 300)
                ),
            );
            ExtractionTaskOutcome::Deferred(reason)
        }
        crate::graph_candidate::GraphCandidateResult::Waiting { reason } => {
            crate::log::warn(
                "worker",
                &format!(
                    "graph candidate extraction waiting for dependency: {}",
                    crate::db::truncate_str(&reason, 300)
                ),
            );
            ExtractionTaskOutcome::Waiting(reason)
        }
        _ => ExtractionTaskOutcome::Done { to_event_id: None },
    }
}

fn user_context_candidate_task_outcome(
    result: crate::user_context::extraction::UserContextCandidateExtractResult,
) -> ExtractionTaskOutcome {
    match result {
        crate::user_context::extraction::UserContextCandidateExtractResult::EmptyRange => {
            ExtractionTaskOutcome::Done { to_event_id: None }
        }
        crate::user_context::extraction::UserContextCandidateExtractResult::NoCandidates {
            to_event_id,
        } => ExtractionTaskOutcome::Done {
            to_event_id: Some(to_event_id),
        },
        crate::user_context::extraction::UserContextCandidateExtractResult::Written {
            to_event_id,
            ..
        } => ExtractionTaskOutcome::Done {
            to_event_id: Some(to_event_id),
        },
    }
}

fn retry_backoff_secs(attempt: i64) -> i64 {
    match attempt {
        0 => 5,
        1 => 15,
        2 => 45,
        3 => 120,
        4 => 300,
        _ => 900,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn done_outcome_carries_actual_covered_event_id_for_cursor_advance() {
        let outcome = memory_candidate_task_outcome(MemoryCandidateResult::Written {
            candidates: 1,
            promoted: 0,
            pending_review: 0,
            to_event_id: 3,
        });

        assert_eq!(
            outcome,
            ExtractionTaskOutcome::Done {
                to_event_id: Some(3)
            },
            "done must report the event id actually covered by processing, not the claim-time watermark snapshot"
        );
    }

    #[test]
    fn memory_candidate_defer_preserves_range_for_reprocessing() {
        let outcome = memory_candidate_task_outcome(MemoryCandidateResult::Deferred {
            reason: "ambiguous conflict".to_string(),
        });

        assert_eq!(
            outcome,
            ExtractionTaskOutcome::Deferred("ambiguous conflict".to_string())
        );
    }

    #[test]
    fn graph_candidate_defer_preserves_range_for_reprocessing() {
        let outcome =
            graph_candidate_task_outcome(crate::graph_candidate::GraphCandidateResult::Deferred {
                reason: "ambiguous graph conflict".to_string(),
            });

        assert_eq!(
            outcome,
            ExtractionTaskOutcome::Deferred("ambiguous graph conflict".to_string())
        );
    }

    #[test]
    fn graph_candidate_waiting_preserves_dependency_reason() {
        let outcome =
            graph_candidate_task_outcome(crate::graph_candidate::GraphCandidateResult::Waiting {
                reason: "memory review pending".to_string(),
            });

        assert_eq!(
            outcome,
            ExtractionTaskOutcome::Waiting("memory review pending".to_string())
        );
    }

    #[test]
    fn user_context_candidate_done_carries_covered_event_id() {
        let outcome = user_context_candidate_task_outcome(
            crate::user_context::extraction::UserContextCandidateExtractResult::Written {
                candidates: 1,
                promoted: 1,
                pending_review: 0,
                to_event_id: 42,
            },
        );

        assert_eq!(
            outcome,
            ExtractionTaskOutcome::Done {
                to_event_id: Some(42)
            }
        );
    }
}
