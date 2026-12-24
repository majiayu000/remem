use crate::adapter::{EventSummary, ParsedHookEvent};
use crate::db::{self, test_support::ScopedTestDataDir};

use super::super::spill::{spill_capture_event, SPILL_REASON_CAPTURE_PERSISTENCE_FAILED};
use super::observe_input;

#[tokio::test]
async fn observe_log_redacts_credentials_and_keeps_file_paths() -> anyhow::Result<()> {
    let _test_dir = ScopedTestDataDir::new("observe-log-redaction");
    drop(db::open_db()?);
    for (tool_name, tool_input) in [
        (
            "Bash",
            serde_json::json!({
                "command": "OPENAI_API_KEY=sk-testFAKE1234567890abcdef ./deploy.sh"
            }),
        ),
        (
            "Bash",
            serde_json::json!({
                "command": "set -e\n./deploy.sh ghp_FAKE1234567890abcdef1234"
            }),
        ),
        (
            "Bash",
            serde_json::json!({ "command": "deployer AKIAIOSFODNN7EXAMPLE" }),
        ),
        (
            "Edit",
            serde_json::json!({
                "file_path": "/tmp/remem/src/observe/hook/projection_tests_v2.rs",
                "old_string": "a",
                "new_string": "b"
            }),
        ),
    ] {
        let input = serde_json::json!({
            "session_id": "sess-log-redaction",
            "cwd": "/tmp/remem",
            "tool_name": tool_name,
            "tool_input": tool_input,
            "tool_response": {"exitCode": 0}
        })
        .to_string();
        observe_input(&input, Some("claude-code")).await?;
    }

    let log = std::fs::read_to_string(db::data_dir().join("remem.log"))?;
    assert!(!log.contains("sk-testFAKE"), "{log}");
    assert!(!log.contains("ghp_FAKE"), "{log}");
    assert!(!log.contains("AKIAIOS"), "{log}");
    assert!(log.contains("OPENAI_API_KEY=[REDACTED]"), "{log}");
    assert!(log.contains("./deploy.sh [REDACTED]"), "{log}");
    assert!(log.contains("projection_tests_v2.rs"), "{log}");
    Ok(())
}

/// The `EVENT` lines of `remem.log`, without migration and git diagnostics.
fn logged_events() -> anyhow::Result<String> {
    let log = std::fs::read_to_string(db::data_dir().join("remem.log"))?;
    Ok(log
        .lines()
        .filter(|line| line.contains(" EVENT "))
        .collect::<Vec<_>>()
        .join("\n"))
}

const BOUNDARY_SECRETS: [(&str, &str); 4] = [
    ("", "ghp_FAKE1234567890abcdef1234"),
    ("", "sk-testFAKE1234567890abcdef"),
    ("", "AKIAIOSFODNN7EXAMPLE"),
    ("API_KEY=", "vQ7hunterFAKEpass42"),
];

/// Record one Claude Code tool call and return its stored summary and detail.
fn record_tool_call(
    conn: &rusqlite::Connection,
    event_id: &str,
    tool_name: &str,
    tool_input: serde_json::Value,
    tool_response: serde_json::Value,
) -> anyhow::Result<(String, String)> {
    let payload = serde_json::json!({
        "session_id": "sess-log-boundary", "cwd": "/tmp/remem",
        "tool_name": tool_name, "tool_input": tool_input, "tool_response": tool_response
    });
    let (adapter, event) =
        super::detect_adapter_for_host(&payload.to_string(), Some("claude-code"))
            .expect("Claude Code input should be recognized");
    let summary = adapter
        .classify_event(&event)
        .expect("tool call should have a summary");
    super::record_observed_event_with_id(conn, adapter.name(), event_id, &event, &summary, &[])?;
    Ok((summary.summary, summary.detail.unwrap_or_default()))
}

fn assert_no_fragment(text: &str, secret: &str, context: &str) {
    for start in 0..=secret.len() - 4 {
        let fragment = &secret[start..start + 4];
        assert!(
            !text.contains(fragment),
            "{context}: {fragment:?} in {text}"
        );
    }
}

#[test]
fn observe_log_has_no_secret_fragment_at_any_truncation_offset() -> anyhow::Result<()> {
    let _test_dir = ScopedTestDataDir::new("observe-log-boundary");
    let conn = rusqlite::Connection::open_in_memory()?;
    crate::migrate::run_migrations(&conn)?;
    let ok = serde_json::json!({"exitCode": 0});
    for (index, (key, secret)) in BOUNDARY_SECRETS.into_iter().enumerate() {
        // The labels are cut at 40, 60 or 80 bytes, so this range moves the
        // secret from fully inside each label to fully outside it.
        for pad in 0..=80 {
            let text = format!("{} {key}{secret} --region us", "x".repeat(pad));
            for (tool_name, tool_input) in [
                (
                    "Bash",
                    serde_json::json!({"command": format!("run {text}")}),
                ),
                (
                    "Bash",
                    serde_json::json!({"command": format!("rg {text} src/lib.rs")}),
                ),
                ("Agent", serde_json::json!({ "description": text })),
                ("Grep", serde_json::json!({"pattern": text, "path": "src"})),
                ("Glob", serde_json::json!({ "pattern": text })),
            ] {
                let context = format!("{tool_name} {key}{secret} pad={pad}");
                let event_id = format!("{index}-{pad}-{tool_name}-{tool_input}");
                let (summary, _) =
                    record_tool_call(&conn, &event_id, tool_name, tool_input, ok.clone())?;
                assert_no_fragment(&summary, secret, &context);
            }
        }
    }

    let log = logged_events()?;
    assert_eq!(log.lines().count(), 4 * 81 * 5);
    for (_, secret) in BOUNDARY_SECRETS {
        assert_no_fragment(&log, secret, "remem.log");
    }
    Ok(())
}

#[test]
fn observe_log_redacts_log_only_shapes_before_truncation() -> anyhow::Result<()> {
    let _test_dir = ScopedTestDataDir::new("observe-log-only-shapes");
    let conn = rusqlite::Connection::open_in_memory()?;
    crate::migrate::run_migrations(&conn)?;
    // Only the log rules recognize these, and only while they are whole.
    for (index, (prefix, secret)) in [
        ("", "9fQ2mZ7LkT4vB8sWc3Xy6RdN1pHjG5uE0aKo"),
        ("https://", "u7hTqL2w@git.example.com/app"),
    ]
    .into_iter()
    .enumerate()
    {
        for pad in 0..=80 {
            // A leading assignment must not exempt the rest of the command.
            let command = format!("API_KEY=short {} {prefix}{secret}", "x".repeat(pad));
            for (tool_name, field) in [("Bash", "command"), ("Agent", "prompt")] {
                record_tool_call(
                    &conn,
                    &format!("{index}-{pad}-{tool_name}"),
                    tool_name,
                    serde_json::json!({ field: command }),
                    serde_json::json!({"exitCode": 0}),
                )?;
            }
        }
    }
    let log = logged_events()?;
    assert_eq!(log.lines().count(), 2 * 81 * 2);
    assert_no_fragment(&log, "9fQ2mZ7LkT4vB8sWc3Xy6RdN1pHjG5uE0aKo", "remem.log");
    assert_no_fragment(&log, "u7hTqL2w", "remem.log");
    Ok(())
}

#[test]
fn stored_stderr_has_no_secret_fragment_at_the_truncation_offset() -> anyhow::Result<()> {
    let _test_dir = ScopedTestDataDir::new("observe-stderr-boundary");
    let conn = rusqlite::Connection::open_in_memory()?;
    crate::migrate::run_migrations(&conn)?;
    for (index, (key, secret)) in BOUNDARY_SECRETS.into_iter().enumerate() {
        for pad in 460..=500 {
            let stderr = format!("{} {key}{secret} denied", "x".repeat(pad));
            let (_, detail) = record_tool_call(
                &conn,
                &format!("{index}-{pad}"),
                "Bash",
                serde_json::json!({"command": "./deploy.sh"}),
                serde_json::json!({"exitCode": 1, "stderr": stderr}),
            )?;
            assert!(detail.starts_with("xxxx"), "{detail}");
            assert_no_fragment(&detail, secret, &format!("stderr {key}{secret} pad={pad}"));
        }
    }
    Ok(())
}

#[test]
fn stored_summaries_keep_ordinary_commands_verbatim() -> anyhow::Result<()> {
    let _test_dir = ScopedTestDataDir::new("observe-summary-readable");
    let conn = rusqlite::Connection::open_in_memory()?;
    crate::migrate::run_migrations(&conn)?;
    for (index, command) in [
        "git push -u origin fix/redact-before-truncate",
        "docker run --user 1000 app:1.2.3",
        "git checkout 87da39b7c0ffee1234567890abcdef1234567890",
        "cargo test --lib observe::hook::projection_tests_v2::case",
        "python3 /srv/app2/releases/2026-12-24/scripts/migrate_v2.py",
        "OPENAI_API_KEY=$KEY ./deploy.sh",
    ]
    .into_iter()
    .enumerate()
    {
        let (summary, _) = record_tool_call(
            &conn,
            &format!("readable-{index}"),
            "Bash",
            serde_json::json!({ "command": command }),
            serde_json::json!({"exitCode": 0}),
        )?;
        assert_eq!(summary, format!("Run `{command}` (exit 0)"));
        let stored: String = conn.query_row(
            "SELECT summary FROM events ORDER BY id DESC LIMIT 1",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(stored, summary);
    }

    let log = std::fs::read_to_string(db::data_dir().join("remem.log"))?;
    assert!(
        log.contains("/srv/app2/releases/2026-12-24/scripts/migrate_v2.py"),
        "{log}"
    );
    Ok(())
}

#[tokio::test]
async fn observe_spills_projection_failure_and_replays_capture_once() -> anyhow::Result<()> {
    let _test_dir = ScopedTestDataDir::new("observe-persist-failure-spill");
    let failing_input = serde_json::json!({
        "session_id": "sess-persist-fail",
        "cwd": "/tmp/remem",
        "tool_name": "Edit",
        "tool_input": {"file_path": "src/lib.rs"},
        "tool_response": {"content": "edited"}
    })
    .to_string();

    let conn = db::open_db()?;
    conn.execute_batch(
        "CREATE TRIGGER fail_events_insert
         BEFORE INSERT ON events
         BEGIN
             SELECT RAISE(FAIL, 'events blocked');
         END;",
    )?;
    drop(conn);

    let err = observe_input(&failing_input, Some("claude-code"))
        .await
        .expect_err("event insert failure should spill");
    assert!(err.to_string().contains("events blocked"), "{err}");
    assert!(crate::db::data_dir().join("capture-spill.jsonl").exists());

    let conn = db::open_db()?;
    let partial_captures: i64 = conn.query_row(
        "SELECT COUNT(*) FROM captured_events WHERE session_id = 'sess-persist-fail'",
        [],
        |row| row.get(0),
    )?;
    let partial_events: i64 = conn.query_row(
        "SELECT COUNT(*) FROM events WHERE session_id = 'sess-persist-fail'",
        [],
        |row| row.get(0),
    )?;
    let partial_tasks: i64 = conn.query_row(
        "SELECT COUNT(*) FROM extraction_tasks WHERE session_row_id IN (
             SELECT id FROM sessions WHERE session_id = 'sess-persist-fail'
         )",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(partial_captures, 0);
    assert_eq!(partial_events, 0);
    assert_eq!(partial_tasks, 0);
    let partial_drop: (i64, i64) = conn.query_row(
        "SELECT COUNT(*), COUNT(recovered_event_id)
         FROM capture_drop_events
         WHERE session_id = 'sess-persist-fail'
           AND reason = 'capture_persistence_failed'",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let partial_stats = db::query_system_stats(&conn)?;
    assert_eq!(partial_drop, (1, 0));
    assert_eq!(partial_stats.actionable_capture_drops, 1);
    assert_eq!(partial_stats.unrecovered_capture_spills, 1);
    conn.execute_batch("DROP TRIGGER fail_events_insert;")?;
    drop(conn);

    let replay_trigger = serde_json::json!({
        "session_id": "sess-replay-trigger",
        "cwd": "/tmp/remem",
        "tool_name": "Edit",
        "tool_input": {"file_path": "src/other.rs"},
        "tool_response": {"content": "edited"}
    })
    .to_string();
    observe_input(&replay_trigger, Some("claude-code")).await?;

    let conn = db::open_db()?;
    assert!(db::data_dir().join("capture-spill.jsonl").exists());
    assert_eq!(crate::observe::replay_spilled_capture_events(&conn)?, 1);
    let replayed_captures: i64 = conn.query_row(
        "SELECT COUNT(*) FROM captured_events WHERE session_id = 'sess-persist-fail'",
        [],
        |row| row.get(0),
    )?;
    let replayed_events: i64 = conn.query_row(
        "SELECT COUNT(*) FROM events WHERE session_id = 'sess-persist-fail'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(replayed_captures, 1);
    assert_eq!(replayed_events, 1);
    let linked_event_id: i64 = conn.query_row(
        "SELECT captured_event_id FROM events WHERE session_id = 'sess-persist-fail'",
        [],
        |row| row.get(0),
    )?;
    assert!(linked_event_id > 0);
    let replayed_drop: (String, Option<i64>) = conn.query_row(
        "SELECT reason, recovered_event_id
         FROM capture_drop_events
         WHERE session_id = 'sess-persist-fail'",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let replayed_stats = db::query_system_stats(&conn)?;
    assert_eq!(replayed_drop.0, SPILL_REASON_CAPTURE_PERSISTENCE_FAILED);
    assert!(replayed_drop.1.is_some());
    assert_eq!(replayed_stats.actionable_capture_drops, 0);
    assert_eq!(replayed_stats.unrecovered_capture_spills, 0);
    assert!(!crate::db::data_dir().join("capture-spill.jsonl").exists());

    let replayed_event_id: String = conn.query_row(
        "SELECT event_id FROM captured_events WHERE session_id = 'sess-persist-fail'",
        [],
        |row| row.get(0),
    )?;
    let replayed_summary = conn.query_row(
        "SELECT event_type, summary, detail, files, exit_code
         FROM events
         WHERE session_id = 'sess-persist-fail'",
        [],
        |row| {
            Ok(EventSummary {
                event_type: row.get(0)?,
                summary: row.get(1)?,
                detail: row.get(2)?,
                files_json: row.get(3)?,
                exit_code: row.get(4)?,
            })
        },
    )?;
    drop(conn);

    let replayed_event = ParsedHookEvent {
        session_id: "sess-persist-fail".to_string(),
        cwd: Some("/tmp/remem".to_string()),
        project: "/tmp/remem".to_string(),
        reference_time_epoch: None,
        tool_name: "Edit".to_string(),
        tool_input: Some(serde_json::json!({"file_path": "src/lib.rs"})),
        tool_response: Some(serde_json::json!({"content": "edited"})),
    };
    spill_capture_event(
        "claude-code",
        &replayed_event_id,
        &replayed_event,
        &replayed_summary,
        SPILL_REASON_CAPTURE_PERSISTENCE_FAILED,
        &anyhow::anyhow!("retry same partial capture"),
    )?;
    observe_input(&replay_trigger, Some("claude-code")).await?;

    let conn = db::open_db()?;
    assert_eq!(crate::observe::replay_spilled_capture_events(&conn)?, 0);
    assert!(!db::data_dir().join("capture-spill.jsonl").exists());
    let retry_replayed_events: i64 = conn.query_row(
        "SELECT COUNT(*) FROM events WHERE session_id = 'sess-persist-fail'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(retry_replayed_events, 1);
    Ok(())
}

#[test]
fn dsh_assistant_capture_requires_corroboration_for_summary_promotion() -> anyhow::Result<()> {
    let cwd = ScopedTestDataDir::new_offline("dsh-assistant-provenance");
    std::fs::create_dir_all(&cwd.path)?;
    let decision = "Use source kind telemetry for summary promotion gate";
    for (tool_host, tool_name, tool_content) in [
        ("deepseek-harness", "fixture_probe", None),
        (
            "deepseek-harness",
            "fixture_probe",
            Some("cargo test passed"),
        ),
        ("deepseek-harness", "browser_search", Some(decision)),
        ("deepseek-harness", "Read", Some(decision)),
        ("claude-code", "Bash", Some(decision)),
    ] {
        let mut conn = rusqlite::Connection::open_in_memory()?;
        crate::migrate::run_migrations(&conn)?;
        let mut project = String::new();
        let mut assistant_id = 0;
        let mut event_ids = Vec::new();
        let mut source_texts = Vec::new();
        // Exercise the real DSH adapter and durable observe writer. Repeating an
        // assistant claim, even beside an unrelated tool result, is not support.
        for (index, (host, tool_name, content)) in [
            Some(("deepseek-harness", "assistant/message", decision)),
            Some(("deepseek-harness", "assistant/message", decision)),
            tool_content.map(|content| (tool_host, tool_name, content)),
        ]
        .into_iter()
        .flatten()
        .enumerate()
        {
            let payload = serde_json::json!({
                "host": host, "session_id": "dsh-provenance",
                "cwd": cwd.path, "tool_name": tool_name,
                "tool_input": {"command": "cargo test", "dsh_event_type":
                    if index < 2 { "assistant/message" } else { "tool/result" }},
                "tool_response": {"text": content, "exitCode": 0}
            });
            let (adapter, event) = super::detect_adapter_for_host(&payload.to_string(), Some(host))
                .expect("DSH input should be recognized");
            let summary = adapter.classify_event(&event).unwrap();
            project = event.project.clone();
            let id = super::record_observed_event_with_id(
                &conn,
                adapter.name(),
                &format!("dsh-{index}"),
                &event,
                &summary,
                &[],
            )?;
            event_ids.push(id);
            source_texts.push(conn.query_row(
                "SELECT content_text FROM captured_events WHERE id = ?1",
                [id],
                |row| row.get(0),
            )?);
            if index == 0 {
                assistant_id = id;
            }
        }
        let project_id = conn.query_row(
            "SELECT project_id FROM captured_events WHERE id = ?1",
            [assistant_id],
            |row| row.get(0),
        )?;
        assert_eq!(
            crate::memory::promote::promote_summary_to_memory_candidates_with_evidence(
                &mut conn,
                "dsh-provenance",
                project_id,
                &project,
                &event_ids,
                &source_texts,
                None,
                Some(decision),
                None,
                None,
            )?,
            1
        );
        let (status, trust, reason, memory_count): (String, String, Option<String>, i64) = conn
            .query_row(
                "SELECT review_status, source_trust_class, auto_promote_block_reason,
                    (SELECT COUNT(*) FROM memories) FROM memory_candidates",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )?;
        if tool_host == "claude-code" {
            assert_eq!(
                (status.as_str(), trust.as_str(), reason, memory_count),
                ("auto_promoted", "local_tool_output", None, 1)
            );
        } else {
            assert_eq!(
                status, "pending_review",
                "assistant-only claim auto-promoted; tool={tool_content:?}"
            );
            assert_eq!(trust, "external_content");
            assert_eq!(reason.as_deref(), Some("source_trust_below_floor"));
            assert_eq!(memory_count, 0);
        }
        let (kind, role, tool, content): (String, Option<String>, Option<String>, String) = conn
            .query_row(
            "SELECT event_type, role, tool_name, content_text FROM captured_events WHERE id = ?1",
            [assistant_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )?;
        assert_eq!(kind, "message");
        assert_eq!(role.as_deref(), Some("assistant"));
        assert_eq!(tool, None);
        assert!(content.contains(decision));
    }
    Ok(())
}

#[test]
fn dsh_colliding_tool_name_keeps_durable_tool_provenance() -> anyhow::Result<()> {
    let conn = rusqlite::Connection::open_in_memory()?;
    crate::migrate::run_migrations(&conn)?;
    for (source, kind, role, tool) in [
        (
            "tool/result",
            "tool_result",
            None,
            Some("assistant/message"),
        ),
        ("assistant/message", "message", Some("assistant"), None),
    ] {
        let payload = serde_json::json!({
            "host": "deepseek-harness", "session_id": "dsh-collision",
            "cwd": "/tmp/dsh-collision", "tool_name": "assistant/message",
            "tool_input": {"dsh_event_type": source,
                "arguments": {"dsh_event_type": "assistant/message"}},
            "tool_response": {"text": "captured evidence"}
        });
        let (adapter, event) =
            super::detect_adapter_for_host(&payload.to_string(), Some("deepseek-harness"))
                .expect("DSH event should be recognized");
        let summary = adapter.classify_event(&event).unwrap();
        let id =
            super::record_capture_event_with_id(&conn, adapter.name(), source, &event, &summary)?;
        let stored: (String, Option<String>, Option<String>) = conn.query_row(
            "SELECT event_type, role, tool_name FROM captured_events WHERE id = ?1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        assert_eq!(stored.0, kind);
        assert_eq!(stored.1.as_deref(), role);
        assert_eq!(stored.2.as_deref(), tool);
    }
    Ok(())
}
