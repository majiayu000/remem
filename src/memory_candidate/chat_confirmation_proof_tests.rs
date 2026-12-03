use anyhow::Result;
use rusqlite::{params, Connection};

use crate::memory_candidate::review::{self, ReviewMeta};
use crate::truth::{self, ConfidenceProofArm, MemoryVisibilityReason};

const BELOW_FLOOR: f64 = 0.74;
const PROJECT: &str = "/tmp/remem-chat-confirmed";

fn setup_conn() -> Result<Connection> {
    let conn = Connection::open_in_memory()?;
    conn.execute_batch("PRAGMA foreign_keys=ON;")?;
    crate::migrate::run_migrations(&conn)?;
    Ok(conn)
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

fn capture(
    conn: &Connection,
    project: &str,
    event_type: &str,
    content: &str,
    created_at: i64,
) -> Result<i64> {
    let override_id = format!("chat-confirmation-{content}-{created_at}");
    Ok(crate::db::record_captured_event_with_id_and_created_at(
        conn,
        &crate::db::CaptureEventInput {
            host: "codex-cli",
            session_id: "chat-confirmation-session",
            project,
            cwd: None,
            event_type,
            role: Some(if event_type == "user_prompt_submit" {
                "user"
            } else {
                "assistant"
            }),
            tool_name: None,
            content,
            task_kind: None,
        },
        Some(&override_id),
        created_at,
    )?
    .event_row_id)
}

fn user_prompt(conn: &Connection, project: &str, created_at: i64) -> Result<i64> {
    capture(
        conn,
        project,
        "user_prompt_submit",
        "yes, keep those",
        created_at,
    )
}

fn insert_candidate_at(
    conn: &Connection,
    fixture: &str,
    memory_type: &str,
    created_at: i64,
) -> Result<i64> {
    let evidence = capture(conn, PROJECT, "tool_result", fixture, created_at - 1)?;
    let project_id: i64 = conn.query_row(
        "SELECT project_id FROM captured_events WHERE id = ?1",
        [evidence],
        |row| row.get(0),
    )?;
    conn.execute(
        "INSERT INTO memory_candidates
         (project_id, scope, memory_type, topic_key, text, evidence_event_ids,
          confidence, risk_class, review_status, created_at_epoch, updated_at_epoch)
         VALUES (?1, 'project', ?2, ?3, ?4, ?5, ?6, 'medium', 'pending_review', ?7, ?7)",
        params![
            project_id,
            memory_type,
            format!("topic-{fixture}"),
            format!("Reviewed memory for {fixture}"),
            serde_json::to_string(&[evidence])?,
            BELOW_FLOOR,
            created_at,
        ],
    )?;
    Ok(conn.last_insert_rowid())
}

fn insert_candidate(conn: &Connection, fixture: &str, memory_type: &str) -> Result<i64> {
    insert_candidate_at(conn, fixture, memory_type, now() - 600)
}

fn approve(conn: &mut Connection, id: i64, event: Option<i64>) -> Result<Option<i64>> {
    review::approve_candidate_cited(conn, id, None, None, event)
}

/// A candidate approved with a valid citation; returns (candidate, memory, event).
fn confirmed(conn: &mut Connection, fixture: &str, memory_type: &str) -> Result<(i64, i64, i64)> {
    let id = insert_candidate(conn, fixture, memory_type)?;
    let event = user_prompt(conn, PROJECT, now() - 60)?;
    let memory = approve(conn, id, Some(event))?.expect("cited approval should promote");
    Ok((id, memory, event))
}

fn citation(conn: &Connection, id: i64) -> Result<(String, Option<String>, Option<i64>)> {
    Ok(conn.query_row(
        "SELECT review_status, review_attestation, review_confirmation_event_id
         FROM memory_candidates WHERE id = ?1",
        [id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?)
}

fn reason(conn: &Connection, memory_id: i64) -> Result<MemoryVisibilityReason> {
    Ok(truth::classify_memory(conn, memory_id, now())?.reason)
}

#[test]
fn valid_citation_attests_and_admits_a_below_floor_memory() -> Result<()> {
    let mut conn = setup_conn()?;
    let (id, memory_id, event) = confirmed(&mut conn, "admit", "bugfix")?;

    assert_eq!(
        citation(&conn, id)?,
        (
            "approved".into(),
            Some("chat_confirmation_v1".into()),
            Some(event)
        )
    );
    let visibility = truth::classify_memory(&conn, memory_id, now())?;
    assert!(visibility.current_context_eligible, "{visibility:?}");
    assert_eq!(visibility.reason, MemoryVisibilityReason::CurrentEligible);
    assert_eq!(
        truth::confidence_proof_arm(&conn, memory_id, now())?,
        Some(ConfidenceProofArm::ChatConfirmation)
    );
    assert_eq!(
        truth::count_chat_confirmation_proof_admissions(&conn, now())?,
        1
    );
    let stats =
        crate::memory_candidate::review_stats::query_review_attestation_stats(&conn, now())?;
    assert_eq!((stats.approved_attested, stats.approved_unattested), (1, 0));
    assert_eq!(stats.admitted_via_chat_confirmation_proof, 1);
    Ok(())
}

#[test]
fn each_citation_rule_rejects_without_state_change() -> Result<()> {
    type Cite = fn(&Connection, i64) -> Result<i64>;
    let cases: [(&str, i64, Cite); 5] = [
        ("confirmation_event_missing", 600, |_, _| Ok(987_654_321)),
        ("confirmation_event_not_user_prompt", 600, |conn, _| {
            capture(conn, PROJECT, "tool_result", "agent says yes", now() - 60)
        }),
        ("confirmation_event_wrong_project", 600, |conn, _| {
            user_prompt(conn, "/tmp/remem-other-project", now() - 60)
        }),
        (
            "confirmation_event_before_candidate",
            600,
            |conn, candidate_created| user_prompt(conn, PROJECT, candidate_created - 5),
        ),
        ("confirmation_event_expired", 10_000, |conn, _| {
            user_prompt(conn, PROJECT, now() - 7_201)
        }),
    ];
    for (expected, candidate_age, cite) in cases {
        let mut conn = setup_conn()?;
        let created = now() - candidate_age;
        let id = insert_candidate_at(&conn, expected, "bugfix", created)?;
        let event = cite(&conn, created)?;
        let error = approve(&mut conn, id, Some(event)).expect_err(expected);
        assert!(
            format!("{error:#}").starts_with(&format!("{expected}:")),
            "{expected}: {error:#}"
        );
        assert_eq!(citation(&conn, id)?, ("pending_review".into(), None, None));
        let memories: i64 = conn.query_row("SELECT COUNT(*) FROM memories", [], |r| r.get(0))?;
        assert_eq!(memories, 0, "{expected}");
    }
    Ok(())
}

#[test]
fn one_user_message_confirms_at_most_twenty_candidates() -> Result<()> {
    let mut conn = setup_conn()?;
    let event_time = now() - 60;
    let mut ids = Vec::new();
    for index in 0..21 {
        ids.push(insert_candidate(&conn, &format!("cap-{index}"), "bugfix")?);
    }
    let event = user_prompt(&conn, PROJECT, event_time)?;
    for id in &ids[..20] {
        assert!(approve(&mut conn, *id, Some(event))?.is_some());
    }
    let error = approve(&mut conn, ids[20], Some(event)).expect_err("cap");
    assert!(format!("{error:#}").starts_with("confirmation_event_cap_reached:"));
    assert_eq!(citation(&conn, ids[20])?.0, "pending_review");
    Ok(())
}

#[test]
fn unattested_routes_stay_excluded_below_the_floor() -> Result<()> {
    let mut conn = setup_conn()?;
    let event = user_prompt(&conn, PROJECT, now() - 60)?;
    let plain = insert_candidate(&conn, "plain", "bugfix")?;
    let plain_memory = approve(&mut conn, plain, None)?.expect("approve");
    let batched = insert_candidate(&conn, "batch", "bugfix")?;
    let preview = review::BatchPreview {
        ids: vec![batched],
        by_type: Vec::new(),
        by_project: Vec::new(),
        samples: Vec::new(),
    };
    let outcome = review::approve_batch(
        &mut conn,
        &preview,
        &ReviewMeta::batch("agent", "batch-1", None),
    )?;
    // An acknowledged-pattern approval may cite the message; the G2 arm still
    // refuses rows that carry a poisoning acknowledgement.
    let quarantined = insert_candidate(&conn, "ack", "bugfix")?;
    conn.execute(
        "UPDATE memory_candidates
         SET review_status = 'quarantined', quarantine_pattern_id = 'override_previous_instructions',
             quarantine_pattern_version = ?1
         WHERE id = ?2",
        params![crate::memory::poisoning::INSTRUCTION_PATTERN_SET_VERSION, quarantined],
    )?;
    let ack_memory = review::approve_candidate_cited(
        &mut conn,
        quarantined,
        Some("override_previous_instructions"),
        None,
        Some(event),
    )?
    .expect("approve");
    assert_eq!(citation(&conn, quarantined)?.2, Some(event));

    for (candidate, memory) in [
        (plain, plain_memory),
        (batched, outcome.promoted_memory_ids[0]),
        (quarantined, ack_memory),
    ] {
        assert_eq!(
            reason(&conn, memory)?,
            MemoryVisibilityReason::ConfidenceBelowFloor,
            "candidate {candidate}"
        );
    }
    assert_eq!(citation(&conn, plain)?.1, None);
    assert_eq!(citation(&conn, batched)?.1, None);
    assert_eq!(
        truth::count_chat_confirmation_proof_admissions(&conn, now())?,
        0
    );

    let batched_cited = insert_candidate(&conn, "batch-cited", "bugfix")?;
    let mut meta = ReviewMeta::batch("agent", "batch-2", None);
    meta.confirmation_event_id = Some(event);
    let preview = review::BatchPreview {
        ids: vec![batched_cited],
        by_type: Vec::new(),
        by_project: Vec::new(),
        samples: Vec::new(),
    };
    let error = review::approve_batch(&mut conn, &preview, &meta).expect_err("batch citation");
    assert!(format!("{error:#}").starts_with("confirmation_event_batch_unsupported:"));
    assert_eq!(
        citation(&conn, batched_cited)?,
        ("pending_review".into(), None, None)
    );
    Ok(())
}

#[test]
fn forged_attestation_without_bound_receipt_is_not_a_proof() -> Result<()> {
    let mut conn = setup_conn()?;
    let id = insert_candidate(&conn, "forged", "bugfix")?;
    let memory_id = approve(&mut conn, id, None)?.expect("approve");
    let event = user_prompt(&conn, PROJECT, now() - 30)?;
    conn.execute(
        "UPDATE memory_candidates
         SET review_attestation = 'chat_confirmation_v1', review_confirmation_event_id = ?1
         WHERE id = ?2",
        params![event, id],
    )?;
    assert_eq!(
        reason(&conn, memory_id)?,
        MemoryVisibilityReason::ConfidenceBelowFloor
    );
    conn.execute(
        "UPDATE memory_candidates SET review_attestation = 'chat_confirmation_v2' WHERE id = ?1",
        [id],
    )?;
    let stats =
        crate::memory_candidate::review_stats::query_review_attestation_stats(&conn, now())?;
    assert_eq!(
        (stats.approved_attested, stats.approved_unattested),
        (0, 1),
        "unknown attestation values fail closed to unattested"
    );
    Ok(())
}

#[test]
fn deleted_cited_event_voids_the_proof_on_next_read() -> Result<()> {
    let mut conn = setup_conn()?;
    let (id, memory_id, event) = confirmed(&mut conn, "deleted-event", "bugfix")?;
    assert_eq!(
        reason(&conn, memory_id)?,
        MemoryVisibilityReason::CurrentEligible
    );
    conn.execute("DELETE FROM captured_events WHERE id = ?1", [event])?;
    assert_eq!(
        citation(&conn, id)?.2,
        None,
        "citation is cleared with the event"
    );
    assert_eq!(
        reason(&conn, memory_id)?,
        MemoryVisibilityReason::ConfidenceBelowFloor
    );
    Ok(())
}

#[test]
fn read_time_rules_follow_the_cited_event() -> Result<()> {
    for mutation in [
        "UPDATE captured_events SET event_type = 'tool_result' WHERE id = ?1",
        "UPDATE captured_events SET created_at_epoch = 0 WHERE id = ?1",
        "UPDATE captured_events SET project_id = (
             SELECT id FROM projects WHERE project_path = '/tmp/remem-elsewhere') WHERE id = ?1",
    ] {
        let mut conn = setup_conn()?;
        let (_, memory_id, event) = confirmed(&mut conn, "read-time", "bugfix")?;
        user_prompt(&conn, "/tmp/remem-elsewhere", now() - 10)?;
        conn.execute(mutation, [event])?;
        assert_eq!(
            reason(&conn, memory_id)?,
            MemoryVisibilityReason::ConfidenceBelowFloor,
            "{mutation}"
        );
    }
    Ok(())
}

#[test]
fn attested_rows_failing_other_checks_stay_excluded() -> Result<()> {
    let mut conn = setup_conn()?;
    let (_, decision, _) = confirmed(&mut conn, "decision", "decision")?;
    assert_eq!(
        reason(&conn, decision)?,
        MemoryVisibilityReason::CurrentEligible
    );
    conn.execute(
        "UPDATE memories SET state_key_id = NULL WHERE id = ?1",
        [decision],
    )?;
    assert_eq!(
        reason(&conn, decision)?,
        MemoryVisibilityReason::MutableStateIdentityMissing
    );

    let (id, dangling, _) = confirmed(&mut conn, "dangling", "bugfix")?;
    conn.execute(
        "UPDATE memory_candidates SET evidence_event_ids = '[987654321]' WHERE id = ?1",
        [id],
    )?;
    assert_eq!(
        reason(&conn, dangling)?,
        MemoryVisibilityReason::ProvenanceMalformed
    );
    Ok(())
}

#[test]
fn later_rewrite_rescore_or_other_route_receipt_voids_the_proof() -> Result<()> {
    for mutation in [
        "UPDATE memories SET content = content || ' merged' WHERE id = ?1",
        "UPDATE memories SET confidence = 0.79 WHERE id = ?1",
    ] {
        let mut conn = setup_conn()?;
        let (_, memory_id, _) = confirmed(&mut conn, "rewrite", "bugfix")?;
        conn.execute(mutation, [memory_id])?;
        assert_eq!(
            reason(&conn, memory_id)?,
            MemoryVisibilityReason::ConfidenceBelowFloor,
            "{mutation}"
        );
    }
    for route_kind in ["dream_consolidation", "exact_recovery"] {
        let mut conn = setup_conn()?;
        let (_, memory_id, _) = confirmed(&mut conn, "later-route", "bugfix")?;
        // A later activation by another route that leaves the payload intact
        // still becomes the latest receipt and voids the proof.
        conn.execute_batch(&format!(
            "CREATE TEMP TABLE later_receipt AS
                 SELECT * FROM memory_activation_requests WHERE result_memory_id = {memory_id};
             UPDATE later_receipt SET activation_id = 'later:{route_kind}',
                 route_kind = '{route_kind}', source_operation = '{route_kind}';
             INSERT INTO memory_activation_requests SELECT * FROM later_receipt;"
        ))?;
        assert_eq!(
            reason(&conn, memory_id)?,
            MemoryVisibilityReason::ConfidenceBelowFloor,
            "{route_kind}"
        );
    }
    Ok(())
}

#[test]
fn verifier_handles_more_ids_than_one_chunk() -> Result<()> {
    let mut conn = setup_conn()?;
    let (_, memory_id, _) = confirmed(&mut conn, "chunked", "bugfix")?;
    let mut ids = (1_000_000..1_002_000).collect::<Vec<i64>>();
    ids.push(memory_id);
    let proofs = crate::memory_candidate::chat_confirmation_confidence_proofs(&conn, &ids)?;
    assert_eq!(proofs.into_iter().collect::<Vec<_>>(), vec![memory_id]);
    Ok(())
}

#[test]
fn latest_user_prompt_event_is_scoped_to_one_host_session() -> Result<()> {
    let conn = setup_conn()?;
    let first = user_prompt(&conn, PROJECT, now() - 120)?;
    let second = user_prompt(&conn, PROJECT, now() - 60)?;
    assert!(second > first);
    assert_eq!(
        review::latest_user_prompt_event(&conn, "codex-cli", "chat-confirmation-session")?
            .map(|(id, _)| id),
        Some(second)
    );
    assert_eq!(
        review::latest_user_prompt_event(&conn, "claude-code", "chat-confirmation-session")?,
        None
    );
    Ok(())
}
