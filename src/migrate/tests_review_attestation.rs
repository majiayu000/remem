//! GH-1153: v097 adds review attestation columns without writing data, so no
//! memory changes G2 classification.
use anyhow::Result;
use rusqlite::{params, Connection};

use crate::truth::{MemoryVisibilityReason, CURRENT_CONFIDENCE_FLOOR};

fn migrate_through(conn: &Connection, version: i64) -> Result<()> {
    super::state::ensure_migration_table(conn)?;
    for migration in super::MIGRATIONS.iter().filter(|m| m.version <= version) {
        conn.execute_batch(migration.sql)?;
        super::state::mark_applied(conn, migration.version, migration.name)?;
    }
    Ok(())
}

/// Seed one candidate-backed memory per (confidence, review shape) plus a
/// direct-user and a provenance-less memory, all at the pre-v097 schema.
fn seed(conn: &Connection) -> Result<Vec<(i64, MemoryVisibilityReason)>> {
    let outcome = crate::db::record_captured_event(
        conn,
        &crate::db::CaptureEventInput {
            host: "codex-cli",
            session_id: "v097-fixture",
            project: "/tmp/remem-v097",
            cwd: None,
            event_type: "tool_result",
            role: None,
            tool_name: Some("Bash"),
            content: "v097 fixture evidence",
            task_kind: None,
        },
    )?;
    let project_id: i64 = conn.query_row(
        "SELECT project_id FROM captured_events WHERE id = ?1",
        [outcome.event_row_id],
        |row| row.get(0),
    )?;
    let evidence = serde_json::to_string(&[outcome.event_row_id])?;
    let mut expected = Vec::new();
    let shapes = [
        // The 10-27..29 shape: single approvals by the user's account at 0.74.
        (0.74, "approved", Some("single"), None),
        (0.74, "approved", Some("batch"), Some("batch-legacy")),
        (0.74, "auto_promoted", None, None),
        (0.90, "approved", Some("single"), None),
    ];
    for (index, (confidence, status, source, batch)) in shapes.into_iter().enumerate() {
        conn.execute(
            "INSERT INTO memory_candidates
             (project_id, scope, memory_type, topic_key, text, evidence_event_ids, confidence,
              risk_class, review_status, review_actor, reviewed_at_epoch, review_action_source,
              review_batch_id, created_at_epoch, updated_at_epoch)
             VALUES (?1, 'project', 'bugfix', ?2, 'fixture', ?3, ?4, 'medium', ?5,
                     CASE WHEN ?6 IS NULL THEN NULL ELSE 'user' END,
                     CASE WHEN ?6 IS NULL THEN NULL ELSE 10 END, ?6, ?7, 5, 5)",
            params![
                project_id,
                format!("v097-{index}"),
                evidence,
                confidence,
                status,
                source,
                batch
            ],
        )?;
        let candidate_id = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO memories
             (project, title, content, memory_type, created_at_epoch, updated_at_epoch, status,
              source_candidate_id, evidence_event_ids, confidence, valid_from_epoch,
              source_trust_class)
             VALUES ('/tmp/remem-v097', ?1, 'fixture', 'bugfix', 5, 5, 'active', ?2, ?3, ?4, 5,
                     'local_tool_output')",
            params![format!("v097 {index}"), candidate_id, evidence, confidence],
        )?;
        expected.push((
            conn.last_insert_rowid(),
            if confidence < CURRENT_CONFIDENCE_FLOOR {
                MemoryVisibilityReason::ConfidenceBelowFloor
            } else {
                MemoryVisibilityReason::CurrentEligible
            },
        ));
    }
    conn.execute(
        "INSERT INTO memories
         (project, title, content, memory_type, created_at_epoch, updated_at_epoch, status,
          source_trust_class)
         VALUES ('/tmp/remem-v097', 'direct', 'fixture', 'bugfix', 5, 5, 'active', 'user_prompt'),
                ('/tmp/remem-v097', 'legacy', 'fixture', 'bugfix', 5, 5, 'active',
                 'local_tool_output')",
        [],
    )?;
    let last = conn.last_insert_rowid();
    expected.push((last - 1, MemoryVisibilityReason::CurrentEligible));
    expected.push((last, MemoryVisibilityReason::ProvenanceMissing));
    Ok(expected)
}

fn snapshot(conn: &Connection) -> Result<Vec<String>> {
    let mut rows = Vec::new();
    for sql in [
        "SELECT json_array(id, confidence, review_status, review_actor, text,
                review_action_source, review_batch_id, updated_at_epoch)
         FROM memory_candidates ORDER BY id",
        "SELECT json_array(id, status, confidence, source_candidate_id, valid_from_epoch,
                updated_at_epoch)
         FROM memories ORDER BY id",
    ] {
        let mut statement = conn.prepare(sql)?;
        rows.extend(
            statement
                .query_map([], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?,
        );
    }
    Ok(rows)
}

#[test]
fn v097_writes_no_data_and_changes_no_classification() -> Result<()> {
    let conn = Connection::open_in_memory()?;
    conn.execute_batch("PRAGMA foreign_keys=ON;")?;
    migrate_through(&conn, 96)?;
    let expected = seed(&conn)?;
    let before = snapshot(&conn)?;

    super::run_migrations(&conn)?;

    assert_eq!(
        snapshot(&conn)?,
        before,
        "v097 must not rewrite existing rows"
    );
    let attested: i64 = conn.query_row(
        "SELECT COUNT(*) FROM memory_candidates
         WHERE review_attestation IS NOT NULL OR review_confirmation_event_id IS NOT NULL",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(
        attested, 0,
        "no existing approval is backfilled as attested"
    );
    let ids = expected.iter().map(|(id, _)| *id).collect::<Vec<_>>();
    let classified = crate::truth::classify_memories(&conn, &ids, 100)?;
    for (id, reason) in expected {
        assert_eq!(classified[&id].reason, reason, "memory {id}");
    }
    assert!(super::schema_drift::validate_schema_invariants(&conn)?.is_empty());
    Ok(())
}
