//! GH-1153: HTTP approve and safe-approve accept `confirmed_by_event`.
use axum::{
    body::to_bytes,
    http::{Method, StatusCode},
};
use rusqlite::params;
use serde_json::{json, Value};
use tower::ServiceExt;

use crate::api::DbState;
use crate::db;
use crate::db::test_support::ScopedTestDataDir;

use super::super::authorized_json_request;

const PROJECT: &str = "/tmp/remem-api-chat-confirmation";

/// Returns (candidate id, user message event id) in the same project.
fn fixture(name: &str) -> anyhow::Result<(i64, i64)> {
    let conn = db::open_db()?;
    let now = chrono::Utc::now().timestamp();
    let capture = |event_type: &str, content: &str, created_at: i64| {
        let tool = event_type == "file_edit";
        db::record_captured_event_with_id_and_created_at(
            &conn,
            &db::CaptureEventInput {
                host: "codex-cli",
                session_id: name,
                project: PROJECT,
                cwd: None,
                event_type,
                role: Some(if tool { "tool" } else { "user" }),
                tool_name: tool.then_some("Edit"),
                content,
                task_kind: None,
            },
            Some(&format!("{name}-{event_type}")),
            created_at,
        )
    };
    let evidence = capture("file_edit", "api attestation evidence", now - 120)?;
    let prompt = capture("user_prompt_submit", "yes, keep that", now - 30)?;
    let project_id: i64 = conn.query_row(
        "SELECT project_id FROM captured_events WHERE id = ?1",
        [evidence.event_row_id],
        |row| row.get(0),
    )?;
    conn.execute(
        "INSERT INTO memory_candidates
         (project_id, scope, memory_type, topic_key, text, evidence_event_ids,
          confidence, risk_class, review_status, created_at_epoch, updated_at_epoch)
         VALUES (?1, 'project', 'bugfix', ?2, 'API attestation candidate', ?3, 0.74,
                 'medium', 'pending_review', ?4, ?4)",
        params![
            project_id,
            format!("topic-{name}"),
            serde_json::to_string(&[evidence.event_row_id])?,
            now - 100
        ],
    )?;
    Ok((conn.last_insert_rowid(), prompt.event_row_id))
}

async fn post(uri: String, body: Value) -> anyhow::Result<(StatusCode, Value)> {
    crate::api::ensure_api_token()?;
    let token = crate::api::load_api_token()?;
    let app = super::super::super::build_router(0).with_state(DbState);
    let response = app
        .oneshot(authorized_json_request(
            Method::POST,
            &uri,
            &token,
            &serde_json::to_string(&body)?,
        ))
        .await?;
    let status = response.status();
    let body = to_bytes(response.into_body(), usize::MAX).await?;
    Ok((status, serde_json::from_slice(&body)?))
}

fn candidate_state(id: i64) -> anyhow::Result<(String, Option<String>, Option<i64>, i64)> {
    let conn = db::open_db()?;
    Ok(conn.query_row(
        "SELECT review_status, review_attestation, review_confirmation_event_id, version
         FROM memory_candidates WHERE id = ?1",
        [id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
    )?)
}

fn admitted(memory_id: i64) -> anyhow::Result<bool> {
    let conn = db::open_db()?;
    Ok(
        crate::truth::classify_memory(&conn, memory_id, chrono::Utc::now().timestamp())?
            .current_context_eligible,
    )
}

#[tokio::test]
async fn legacy_approve_records_a_valid_citation_and_rejects_a_bad_one() -> anyhow::Result<()> {
    let _test_dir = ScopedTestDataDir::new("api-approve-chat-confirmation");
    let (plain, _) = fixture("legacy-plain")?;
    let (status, payload) = post(format!("/api/v1/candidates/{plain}/approve"), json!({})).await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(candidate_state(plain)?.1, None);
    assert!(!admitted(payload["memory_id"].as_i64().unwrap())?);

    let (missing, _) = fixture("legacy-missing")?;
    let (status, payload) = post(
        format!("/api/v1/candidates/{missing}/approve"),
        json!({"confirmed_by_event": 987_654_321}),
    )
    .await?;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(
        payload["error"]["code"], "confirmation_event_missing",
        "{payload}"
    );
    assert_eq!(candidate_state(missing)?.0, "pending_review");

    let (cited, event) = fixture("legacy-cited")?;
    let (status, payload) = post(
        format!("/api/v1/candidates/{cited}/approve"),
        json!({"confirmed_by_event": event}),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{payload}");
    let state = candidate_state(cited)?;
    assert_eq!(
        (state.1.as_deref(), state.2),
        (Some("chat_confirmation_v1"), Some(event))
    );
    assert!(admitted(payload["memory_id"].as_i64().unwrap())?);
    Ok(())
}

#[tokio::test]
async fn safe_approve_carries_the_citation_and_names_the_failed_rule() -> anyhow::Result<()> {
    let _test_dir = ScopedTestDataDir::new("api-safe-approve-chat-confirmation");
    let safe = |id: i64, version: i64, key: &str, event: Option<i64>| {
        let mut body = json!({
            "reason": "user confirmed in chat",
            "expected_version": version,
            "idempotency_key": key,
        });
        if let Some(event) = event {
            body["confirmed_by_event"] = json!(event);
        }
        post(format!("/api/v1/candidates/{id}/review/approve"), body)
    };

    let (plain, _) = fixture("safe-plain")?;
    let (status, payload) = safe(plain, candidate_state(plain)?.3, "safe-plain-1", None).await?;
    assert_eq!(status, StatusCode::OK, "{payload}");
    assert_eq!(candidate_state(plain)?.1, None);
    assert!(!admitted(payload["memory_id"].as_i64().unwrap())?);

    let (wrong, event) = fixture("safe-wrong")?;
    let conn = db::open_db()?;
    db::record_captured_event(
        &conn,
        &db::CaptureEventInput {
            host: "codex-cli",
            session_id: "elsewhere",
            project: "/tmp/remem-api-elsewhere",
            cwd: None,
            event_type: "tool_result",
            role: None,
            tool_name: None,
            content: "elsewhere",
            task_kind: None,
        },
    )?;
    conn.execute(
        "UPDATE captured_events SET project_id = (
             SELECT id FROM projects WHERE project_path = '/tmp/remem-api-elsewhere')
         WHERE id = ?1",
        [event],
    )?;
    drop(conn);
    let (status, payload) = safe(
        wrong,
        candidate_state(wrong)?.3,
        "safe-wrong-1",
        Some(event),
    )
    .await?;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(
        payload["error"]["code"], "confirmation_event_wrong_project",
        "{payload}"
    );
    assert_eq!(candidate_state(wrong)?.0, "pending_review");

    let (cited, event) = fixture("safe-cited")?;
    let (status, payload) = safe(
        cited,
        candidate_state(cited)?.3,
        "safe-cited-1",
        Some(event),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{payload}");
    let state = candidate_state(cited)?;
    assert_eq!(
        (state.1.as_deref(), state.2),
        (Some("chat_confirmation_v1"), Some(event))
    );
    assert!(admitted(payload["memory_id"].as_i64().unwrap())?);
    Ok(())
}
