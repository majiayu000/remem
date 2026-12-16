use crate::db::{self, test_support::ScopedTestDataDir};

use super::super::run;
use super::{configure_codex_stub, insert_compressible_observations};

fn queue_graph(
    conn: &rusqlite::Connection,
    project: &str,
    session: &str,
    awaiting_review: bool,
) -> anyhow::Result<i64> {
    let event = db::record_captured_event(
        conn,
        &db::CaptureEventInput {
            host: "codex-cli",
            session_id: session,
            project,
            cwd: None,
            event_type: "tool_result",
            role: None,
            tool_name: Some("Bash"),
            content: "Worker writes a local result.",
            task_kind: Some(db::ExtractionTaskKind::GraphCandidate),
        },
    )?;
    let id = event.extraction_task_id.expect("graph task");
    conn.execute(
        "INSERT INTO observations
         (memory_session_id, project, type, host_id, project_id, session_row_id, text,
          evidence_event_ids, created_at_epoch)
         SELECT session_id, ?1, 'discovery', host_id, project_id, session_row_id, content_text,
                json_array(id), unixepoch() FROM captured_events WHERE id = ?2",
        rusqlite::params![project, event.event_row_id],
    )?;
    if awaiting_review {
        conn.execute(
            "INSERT INTO memory_candidates
             (project_id, scope, memory_type, topic_key, text, evidence_event_ids, confidence,
              risk_class, review_status, created_at_epoch, updated_at_epoch)
             SELECT project_id, 'project', 'decision', session_id, content_text, json_array(id),
                    0.91, 'low', 'pending_review', unixepoch(), unixepoch()
             FROM captured_events WHERE id = ?1",
            [event.event_row_id],
        )?;
    }
    Ok(id)
}

#[tokio::test]
async fn four_graph_waits_leave_capacity_and_resume_after_review() -> anyhow::Result<()> {
    let dir = ScopedTestDataDir::new_offline("once-graph-recheck");
    let conn = db::open_db()?;
    let stub = dir.path.join("codex-stub");
    super::install_stub_codex(&stub);
    configure_codex_stub(stub.to_str().unwrap())?;
    for n in 0..4 {
        queue_graph(&conn, "/tmp/waits", &format!("waiting-{n}"), true)?;
    }
    let ready = queue_graph(&conn, "/tmp/waits", "ready", false)?;
    run(true, 10).await?;
    let done: bool = conn.query_row(
        "SELECT status = 'done' FROM extraction_tasks WHERE id = ?1",
        [ready],
        |r| r.get(0),
    )?;
    assert!(done, "four graph waits must leave room for the fifth task");
    let waiting: i64 = conn.query_row(
        "SELECT COUNT(*) FROM extraction_tasks
         WHERE status = 'pending' AND attempts = 0 AND lease_owner IS NULL
           AND lease_expires_epoch IS NULL AND next_retry_epoch - updated_at_epoch = 300
           AND failure_class IS NULL",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(waiting, 4);
    assert_eq!(conn.execute(
        "UPDATE memory_candidates SET review_status = 'rejected' WHERE review_status = 'pending_review'", [],
    )?, 4);
    conn.execute(
        "UPDATE extraction_tasks SET next_retry_epoch = unixepoch() WHERE status = 'pending'",
        [],
    )?;
    run(true, 10).await?;
    let completed: i64 = conn.query_row(
        "SELECT COUNT(*) FROM extraction_tasks WHERE status = 'done' AND attempts = 0",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(completed, 5);
    Ok(())
}

#[tokio::test]
async fn long_wait_streak_admits_other_extraction_within_budget() -> anyhow::Result<()> {
    let dir = ScopedTestDataDir::new_offline("once-wait-streak");
    let conn = db::open_db()?;
    let stub = dir.path.join("codex-stub");
    super::install_stub_codex(&stub);
    configure_codex_stub(stub.to_str().unwrap())?;
    for n in 0..9 {
        queue_graph(
            &conn,
            &format!("/tmp/waits-{n}"),
            &format!("waiting-{n}"),
            true,
        )?;
    }
    for n in 0..6 {
        db::record_captured_event(
            &conn,
            &db::CaptureEventInput {
                host: "codex-cli",
                session_id: &format!("link-{n}"),
                project: "/tmp/links",
                cwd: None,
                event_type: "tool_result",
                role: None,
                tool_name: Some("Bash"),
                content: "No commit in this event.",
                task_kind: Some(db::ExtractionTaskKind::CapturedGitLink),
            },
        )?;
    }
    conn.execute(
        "UPDATE extraction_tasks SET priority = 1 WHERE task_kind = 'graph_candidate'",
        [],
    )?;
    run(true, 10).await?;
    let counts: (i64, i64, i64) = conn.query_row(
        "SELECT SUM(next_retry_epoch IS NOT NULL AND task_kind = 'graph_candidate'),
                SUM(status = 'done' AND task_kind = 'captured_git_link'),
                SUM(status = 'pending' AND task_kind = 'captured_git_link')
         FROM extraction_tasks",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    assert_eq!(counts, (8, 4, 2));
    Ok(())
}

#[tokio::test]
async fn worker_once_stops_after_four_work_items_across_the_real_loop() -> anyhow::Result<()> {
    let _data_dir = ScopedTestDataDir::new("worker-once-work-item-budget");
    configure_codex_stub("/tmp/remem-missing-codex-for-once-budget")?;
    let conn = db::open_db()?;
    for index in 0..6 {
        let project = format!("/tmp/remem-budget-{index}");
        insert_compressible_observations(&conn, &project, 101)?;
        db::enqueue_job(
            &conn,
            "codex-cli",
            db::JobType::Compress,
            &project,
            None,
            "{}",
            200,
        )?;
    }
    drop(conn);

    run(true, 10).await?;

    let conn = db::open_db()?;
    let (attempted, untouched): (i64, i64) = conn.query_row(
        "SELECT
             SUM(CASE WHEN attempt_count = 1 THEN 1 ELSE 0 END),
             SUM(CASE WHEN attempt_count = 0 THEN 1 ELSE 0 END)
         FROM jobs WHERE project LIKE '/tmp/remem-budget-%'",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    anyhow::ensure!(
        attempted == 4,
        "once worker should attempt four AI jobs, got {attempted}"
    );
    anyhow::ensure!(
        untouched == 2,
        "once worker should leave two AI jobs for a later admission, got {untouched}"
    );
    Ok(())
}
