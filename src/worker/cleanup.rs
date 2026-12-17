use anyhow::{Context, Result};
use tokio::time::{Duration, Instant};

use super::admission::IntervalAdmission;
use crate::{db, maintenance};

pub(super) const CLEANUP_PROBE_INTERVAL: Duration = Duration::from_secs(60);
const FTS_MERGE_PAGES: i64 = 64;

pub(super) fn probe_if_due(
    conn: &rusqlite::Connection,
    schedule: &mut IntervalAdmission,
    now: Instant,
) -> Result<Option<db::CleanupEnqueueDecision>> {
    if !schedule.is_due(now) {
        return Ok(None);
    }
    schedule.record_attempt(now);
    let decision =
        db::maybe_enqueue_cleanup_job(conn).context("schedule automatic lifecycle cleanup")?;

    // FTS5 starts a cross-level merge on a negative target and persists
    // progress. Take one step per probe, outside either cleanup transaction.
    let pages = match decision {
        db::CleanupEnqueueDecision::Enqueued(_) => -FTS_MERGE_PAGES,
        _ => FTS_MERGE_PAGES,
    };
    if let Err(error) = conn.execute(
        "INSERT INTO memories_fts(memories_fts, rank) VALUES ('merge', ?1)",
        [pages],
    ) {
        crate::log::error("worker", &format!("memory FTS merge failed: {error}"));
    }
    Ok(Some(decision))
}

pub(super) async fn execute_claimed(
    job: &db::Job,
    lease_owner: &str,
) -> Result<maintenance::CleanupExecution> {
    anyhow::ensure!(
        job.job_type == db::JobType::Cleanup,
        "dedicated cleanup executor received {} job",
        job.job_type.as_str()
    );
    let job_id = job.id;
    let lease_owner = lease_owner.to_string();
    tokio::task::spawn_blocking(move || {
        let conn = db::open_db().context("open database for automatic lifecycle cleanup")?;
        maintenance::execute_automatic_cleanup_job(
            &conn,
            job_id,
            &lease_owner,
            chrono::Utc::now().timestamp(),
        )
    })
    .await
    .context("join automatic lifecycle cleanup task")?
}

pub(super) fn safe_failure_message(error: &anyhow::Error) -> String {
    maintenance::safe_cleanup_error(error)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn once_schedule_probes_only_once() {
        let started = Instant::now();
        let mut schedule = IntervalAdmission::new(true, started, CLEANUP_PROBE_INTERVAL);

        assert!(schedule.is_due(started));
        schedule.record_attempt(started);
        assert!(!schedule.is_due(started + CLEANUP_PROBE_INTERVAL));
    }

    #[test]
    fn daemon_schedule_probes_once_per_minute() {
        let started = Instant::now();
        let mut schedule = IntervalAdmission::new(false, started, CLEANUP_PROBE_INTERVAL);

        assert!(schedule.is_due(started));
        schedule.record_attempt(started);
        assert!(!schedule.is_due(started + CLEANUP_PROBE_INTERVAL - Duration::from_millis(1)));
        assert!(schedule.is_due(started + CLEANUP_PROBE_INTERVAL));
    }

    #[test]
    fn cleanup_probes_consolidate_full_text_in_steps_without_changing_rank() -> Result<()> {
        let conn = rusqlite::Connection::open_in_memory()?;
        crate::migrate::run_migrations(&conn)?;
        conn.execute(
            "INSERT INTO memories_fts(memories_fts, rank) VALUES ('pgsz', 512)",
            [],
        )?;
        // Separate transactions create two segments. Small test pages force
        // the initial merge to leave work for a later probe.
        for batch in 1..=2 {
            conn.execute(
                "WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<600)
                 INSERT INTO memories
                 (project, title, content, memory_type, created_at_epoch, updated_at_epoch)
                 SELECT '/repo', printf('verified %d-%d', ?1, i),
                        printf('migration %08x deployment %08x', i*1234567, i*9876543),
                        'decision', i, i FROM n",
                [batch],
            )?;
        }
        let segments = || {
            conn.query_row(
                "SELECT COUNT(DISTINCT segid) FROM memories_fts_idx",
                [],
                |row| row.get::<_, i64>(0),
            )
        };
        let ranked = || -> Result<Vec<(i64, f64)>> {
            let mut stmt = conn.prepare(
                "SELECT rowid, bm25(memories_fts, 10, 1, 3) AS score
                 FROM memories_fts WHERE memories_fts MATCH 'migration OR verified'
                 ORDER BY score, rowid",
            )?;
            let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        };
        let before = ranked()?;
        assert_eq!(before.len(), 1_200);
        assert_eq!(segments()?, 2);
        let start = Instant::now();
        let mut schedule = IntervalAdmission::new(false, start, CLEANUP_PROBE_INTERVAL);
        assert!(matches!(
            probe_if_due(&conn, &mut schedule, start)?,
            Some(db::CleanupEnqueueDecision::Enqueued(_))
        ));
        assert!(segments()? > 1);
        assert_eq!(ranked()?, before);
        assert!(probe_if_due(&conn, &mut schedule, start)?.is_none());
        for minute in 1..=32 {
            probe_if_due(
                &conn,
                &mut schedule,
                start + CLEANUP_PROBE_INTERVAL * minute,
            )?;
            if segments()? == 1 {
                break;
            }
        }
        assert_eq!(segments()?, 1);
        assert_eq!(ranked()?, before);
        Ok(())
    }

    #[test]
    fn cleanup_failure_message_is_bounded_and_redacted() {
        let error = anyhow::anyhow!("api_key=super-secret-{}", "x".repeat(2_000));

        let message = safe_failure_message(&error);

        assert!(message.contains("[REDACTED]"));
        assert!(!message.contains("super-secret"));
        assert!(message.len() <= 1_000);
    }
}
