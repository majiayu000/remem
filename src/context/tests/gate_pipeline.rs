use rusqlite::{params, Connection};

use super::super::host::HostKind;
use super::super::invocation::ContextInvocation;
use super::super::render::{generate_context_for_test, generate_context_output_for_test};

struct ScopedClaudeHome {
    _guard: crate::runtime_config::TestEnvGuard,
    previous_home: Option<std::ffi::OsString>,
    path: std::path::PathBuf,
}

impl ScopedClaudeHome {
    fn with_incomplete_hooks(label: &str) -> anyhow::Result<Self> {
        // `HOME` is process-wide: take the shared test env lock that every
        // other `HOME` writer takes (#1142). It is reentrant on this thread,
        // so callers that already hold `ScopedTestDataDir` do not deadlock.
        let guard = crate::runtime_config::TEST_ENV_LOCK.lock()?;
        let path = std::env::temp_dir().join(format!(
            "remem-claude-home-{label}-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        let _ = std::fs::remove_dir_all(&path);
        let claude_dir = path.join(".claude");
        std::fs::create_dir_all(&claude_dir)?;
        std::fs::write(
            claude_dir.join("settings.json"),
            r#"{"hooks":{"SessionStart":[{"matcher":"startup|resume|clear|compact","hooks":[{"command":"/tmp/remem context --host claude-code","timeout":15}]}],"UserPromptSubmit":[{"hooks":[{"command":"/tmp/remem session-init --host claude-code","timeout":15}]}],"PreCompact":[{"hooks":[{"command":"/tmp/remem summarize --host claude-code","timeout":120}]}]}}"#,
        )?;
        let previous_home = std::env::var_os("HOME");
        std::env::set_var("HOME", &path);
        Ok(Self {
            _guard: guard,
            previous_home,
            path,
        })
    }
}

impl Drop for ScopedClaudeHome {
    fn drop(&mut self) {
        if let Some(previous) = self.previous_home.as_ref() {
            std::env::set_var("HOME", previous);
        } else {
            std::env::remove_var("HOME");
        }
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn strict_invocation(
    cwd: &str,
    transcript_path: &std::path::Path,
    session_id: &str,
) -> ContextInvocation {
    ContextInvocation {
        cwd: cwd.to_string(),
        project: crate::db::project_from_cwd(cwd),
        session_id: Some(session_id.to_string()),
        transcript_path: Some(transcript_path.to_string_lossy().to_string()),
        source: Some("session_start".to_string()),
        host: HostKind::CodexCli,
        use_colors: false,
        debug: false,
        force: false,
        gate_mode: Some("strict".to_string()),
    }
}

fn claude_startup_invocation(project: &str, session_id: &str) -> ContextInvocation {
    ContextInvocation {
        cwd: project.to_string(),
        project: project.to_string(),
        session_id: Some(session_id.to_string()),
        transcript_path: None,
        source: Some("startup".to_string()),
        host: HostKind::ClaudeCode,
        use_colors: false,
        debug: false,
        force: false,
        gate_mode: Some("auto".to_string()),
    }
}

fn assert_claude_hook_warning(output: &str) {
    assert!(output.contains("## Hook Integrity Warning"), "{output}");
    // Default config keeps rule compilation off, so `rules eval` is not expected.
    assert!(output.contains("3/5 registered"), "{output}");
    assert!(
        output.contains("remem install --target claude --repair"),
        "{output}"
    );
}

fn gate_row(
    conn: &rusqlite::Connection,
    session_id: &str,
) -> anyhow::Result<(i64, Option<String>)> {
    conn.query_row(
        "SELECT suppress_count, data_version
         FROM context_injections
         WHERE session_id = ?1",
        [session_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
    .map_err(Into::into)
}

fn insert_expired_bundle_audit(conn: &Connection, project: &str) -> anyhow::Result<()> {
    conn.execute(
        "INSERT INTO context_injection_items
         (injection_run_id, host, project, injection_key, output_mode, decision,
          item_kind, channel, status, injected_at_epoch)
         VALUES ('expired-run', 'codex-cli', ?1, 'expired-key', 'full', 'emitted',
                 'memory', 'core', 'injected', 1)",
        [project],
    )?;
    conn.execute(
        "INSERT INTO context_bundle_audits
         (injection_run_id, bundle_schema_version, plan_schema_version,
          policy_version, relevance_policy_version, plan_hash, audit_hash,
          degraded_mode, candidates_considered, selected_count, dropped_count,
          token_budget, token_estimate, truncation_reason, audit_json,
          created_at_epoch)
         VALUES ('expired-run', 1, 1, 'router-v1', 'relevance-v1', ?1, ?1,
                 'full', 0, 0, 0, 1, 0, NULL, '{}', 1)",
        ["a".repeat(64)],
    )?;
    Ok(())
}

fn expired_bundle_audit_count(conn: &Connection) -> anyhow::Result<i64> {
    conn.query_row(
        "SELECT COUNT(*) FROM context_bundle_audits
         WHERE injection_run_id = 'expired-run'",
        [],
        |row| row.get(0),
    )
    .map_err(Into::into)
}

#[test]
fn claude_hook_warning_survives_db_open_failure() -> anyhow::Result<()> {
    let data_dir = crate::db::test_support::ScopedTestDataDir::new("context-hook-db-open");
    data_dir.remove_db_files();
    let _home = ScopedClaudeHome::with_incomplete_hooks("db-open")?;
    let project = data_dir.path.to_string_lossy().to_string();

    let output = generate_context_output_for_test(
        claude_startup_invocation(&project, "sess-hook-db-open"),
        true,
    )?;

    assert!(output.contains("failed to open remem database"), "{output}");
    assert_claude_hook_warning(&output);
    Ok(())
}

#[test]
fn claude_hook_warning_survives_context_gate_suppression() -> anyhow::Result<()> {
    let data_dir = crate::db::test_support::ScopedTestDataDir::new("context-hook-gate-suppress");
    let setup = crate::db::test_support::runtime_connection()?;
    drop(setup);
    let _home = ScopedClaudeHome::with_incomplete_hooks("gate-suppress")?;
    let project = data_dir.path.to_string_lossy().to_string();
    let invocation = claude_startup_invocation(&project, "sess-hook-gate-suppress");

    let first = generate_context_output_for_test(invocation.clone(), true)?;
    let second = generate_context_output_for_test(invocation, true)?;

    assert_claude_hook_warning(&first);
    assert_claude_hook_warning(&second);
    assert!(
        second.trim_start().starts_with("## Hook Integrity Warning"),
        "{second}"
    );
    let conn = Connection::open(data_dir.db_path())?;
    let (suppress_count, _) = gate_row(&conn, "sess-hook-gate-suppress")?;
    assert_eq!(suppress_count, 1);
    Ok(())
}

#[test]
fn strict_library_context_pipeline_opens_one_database_connection() -> anyhow::Result<()> {
    let data_dir = crate::db::test_support::ScopedTestDataDir::new("context-single-db-open");
    let setup = crate::db::test_support::runtime_connection()?;
    drop(setup);

    crate::db::test_support::reset_runtime_connection_open_count();
    let cwd = data_dir.path.to_string_lossy().to_string();
    let transcript_path = data_dir.path.join("transcript.jsonl");
    let invocation = strict_invocation(&cwd, &transcript_path, "sess-single-db-open");

    generate_context_for_test(invocation, true)?;

    assert_eq!(crate::db::test_support::runtime_connection_open_count(), 1);
    let conn = crate::db::test_support::runtime_connection()?;
    let (_, data_version) = gate_row(&conn, "sess-single-db-open")?;
    assert!(
        data_version
            .as_deref()
            .is_some_and(|value| !value.is_empty()),
        "first strict render should store a reusable data_version"
    );
    Ok(())
}

#[test]
fn session_start_commits_gate_before_last_close_without_forcing_a_checkpoint() -> anyhow::Result<()>
{
    let dir = crate::db::test_support::ScopedTestDataDir::new_offline("context-start-wal");
    drop(crate::db::test_support::runtime_connection()?);
    let cwd = dir.path.to_string_lossy().to_string();
    let session = "last-close";
    let invocation = strict_invocation(&cwd, &dir.path.join("transcript.jsonl"), session);
    generate_context_for_test(invocation, true)?;
    let wal = dir.db_path().with_extension("db-wal");
    assert!(
        wal.metadata().is_ok_and(|m| m.len() > 32),
        "expected a committed WAL"
    );
    let conn = crate::db::test_support::runtime_connection()?;
    let row = gate_row(&conn, session)?;
    assert!(row.1.is_some());
    assert!(!conn.db_config(rusqlite::config::DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE)?);
    let busy: i64 = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0))?;
    assert_eq!(busy, 0);
    drop(conn);
    assert_eq!(
        row,
        gate_row(&crate::db::test_support::runtime_connection()?, session)?
    );
    Ok(())
}

#[test]
fn strict_pre_render_suppression_still_cleans_expired_bundle_audits() -> anyhow::Result<()> {
    let data_dir = crate::db::test_support::ScopedTestDataDir::new("context-strict-audit-cleanup");
    let setup = crate::db::test_support::runtime_connection()?;
    drop(setup);

    let cwd = data_dir.path.to_string_lossy().to_string();
    let transcript_path = data_dir.path.join("transcript.jsonl");
    let invocation = strict_invocation(&cwd, &transcript_path, "sess-strict-audit-cleanup");
    generate_context_for_test(invocation.clone(), true)?;

    let conn = Connection::open(data_dir.db_path())?;
    insert_expired_bundle_audit(&conn, &invocation.project)?;
    drop(conn);

    let output = generate_context_output_for_test(invocation, true)?;
    assert!(
        output.is_empty(),
        "strict pre-render hit should suppress output"
    );

    let conn = Connection::open(data_dir.db_path())?;
    assert_eq!(expired_bundle_audit_count(&conn)?, 0);
    let (suppress_count, _) = gate_row(&conn, "sess-strict-audit-cleanup")?;
    assert_eq!(suppress_count, 1);
    Ok(())
}

#[test]
fn direct_context_invocation_still_cleans_expired_bundle_audits() -> anyhow::Result<()> {
    let data_dir = crate::db::test_support::ScopedTestDataDir::new("context-direct-audit-cleanup");
    let setup = crate::db::test_support::runtime_connection()?;
    let cwd = data_dir.path.to_string_lossy().to_string();
    let project = crate::db::project_from_cwd(&cwd);
    insert_expired_bundle_audit(&setup, &project)?;
    drop(setup);

    let transcript_path = data_dir.path.join("transcript.jsonl");
    let invocation = strict_invocation(&cwd, &transcript_path, "sess-direct-audit-cleanup");
    generate_context_output_for_test(invocation, false)?;

    let conn = Connection::open(data_dir.db_path())?;
    assert_eq!(expired_bundle_audit_count(&conn)?, 0);
    Ok(())
}

#[test]
fn strict_context_pipeline_does_not_retain_context_load_errors() -> anyhow::Result<()> {
    let data_dir = crate::db::test_support::ScopedTestDataDir::new("context-gate-load-error");
    let setup = crate::db::test_support::runtime_connection()?;
    setup.execute("DROP TABLE memory_lessons", [])?;
    drop(setup);

    let cwd = data_dir.path.to_string_lossy().to_string();
    let transcript_path = data_dir.path.join("transcript.jsonl");
    let invocation = strict_invocation(&cwd, &transcript_path, "sess-gate-load-error");

    generate_context_for_test(invocation, true)?;

    let conn = Connection::open(data_dir.db_path())?;
    let retained_rows: i64 = conn.query_row(
        "SELECT COUNT(*)
         FROM context_injections
         WHERE session_id = 'sess-gate-load-error'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(
        retained_rows, 0,
        "strict gate should not retain or suppress context load error output"
    );
    Ok(())
}

#[test]
fn strict_context_pipeline_load_errors_do_not_suppress_existing_gate_row() -> anyhow::Result<()> {
    let data_dir =
        crate::db::test_support::ScopedTestDataDir::new("context-gate-existing-load-error");
    let setup = crate::db::test_support::runtime_connection()?;
    drop(setup);

    let cwd = data_dir.path.to_string_lossy().to_string();
    let transcript_path = data_dir.path.join("transcript.jsonl");
    let invocation = strict_invocation(&cwd, &transcript_path, "sess-gate-existing-load-error");

    generate_context_for_test(invocation.clone(), true)?;

    let conn = Connection::open(data_dir.db_path())?;
    let (first_suppress_count, first_data_version) =
        gate_row(&conn, "sess-gate-existing-load-error")?;
    assert_eq!(first_suppress_count, 0);
    assert!(first_data_version
        .as_deref()
        .is_some_and(|value| value.starts_with("v3:")));

    conn.execute("DROP TABLE memory_lessons", [])?;
    drop(conn);

    generate_context_for_test(invocation, true)?;

    let conn = Connection::open(data_dir.db_path())?;
    let (second_suppress_count, second_data_version) =
        gate_row(&conn, "sess-gate-existing-load-error")?;
    assert_eq!(
        second_suppress_count, 0,
        "load-error render should fail open instead of suppressing the existing gate row"
    );
    assert_eq!(second_data_version, first_data_version);
    Ok(())
}

#[test]
fn strict_context_pipeline_hybrid_fts_failure_does_not_suppress_existing_gate_row(
) -> anyhow::Result<()> {
    let data_dir = crate::db::test_support::ScopedTestDataDir::new("context-gate-fts-load-error");
    let conn = crate::db::test_support::runtime_connection()?;
    let cwd = data_dir.path.to_string_lossy().to_string();
    let project = crate::db::project_from_cwd(&cwd);
    conn.execute(
        "INSERT INTO workstreams
         (project, title, status, next_action, created_at_epoch, updated_at_epoch,
          source_project, target_project, owner_scope, owner_key, context_class)
         VALUES (?1, 'Hybrid substrate gate check', 'active', 'Read recent context',
                 2000, 2000, ?1, ?1, 'repo', ?1, 'startup_core')",
        params![project],
    )?;
    drop(conn);

    let transcript_path = data_dir.path.join("transcript.jsonl");
    let invocation = strict_invocation(&cwd, &transcript_path, "sess-gate-fts-load-error");
    generate_context_for_test(invocation.clone(), true)?;

    let conn = Connection::open(data_dir.db_path())?;
    let (first_suppress_count, first_data_version) = gate_row(&conn, "sess-gate-fts-load-error")?;
    assert_eq!(first_suppress_count, 0);
    assert!(first_data_version
        .as_deref()
        .is_some_and(|value| value.starts_with("v3:")));

    conn.execute("DROP TABLE memories_fts", [])?;
    drop(conn);

    generate_context_for_test(invocation, true)?;

    let conn = Connection::open(data_dir.db_path())?;
    let (second_suppress_count, second_data_version) = gate_row(&conn, "sess-gate-fts-load-error")?;
    assert_eq!(
        second_suppress_count, 0,
        "hybrid FTS load errors should fail open instead of pre-render suppressing"
    );
    assert_eq!(second_data_version, first_data_version);
    Ok(())
}

#[test]
fn strict_context_pipeline_suppresses_with_null_fts_search_context() -> anyhow::Result<()> {
    let data_dir =
        crate::db::test_support::ScopedTestDataDir::new("context-gate-null-search-context");
    let conn = crate::db::test_support::runtime_connection()?;
    let cwd = data_dir.path.to_string_lossy().to_string();
    let project = crate::db::project_from_cwd(&cwd);
    conn.execute(
        "INSERT INTO memories
         (id, session_id, project, title, content, memory_type, created_at_epoch,
          updated_at_epoch, status, owner_scope, owner_key, target_project)
         VALUES (1, 'sess-source', ?1, 'Null search context', 'Legacy row without search_context.',
                 'decision', 1, 1, 'active', 'repo', ?1, ?1)",
        params![project],
    )?;
    let stored_search_context: Option<String> = conn.query_row(
        "SELECT search_context FROM memories WHERE id = 1",
        [],
        |row| row.get(0),
    )?;
    assert!(stored_search_context.is_none());
    drop(conn);

    let transcript_path = data_dir.path.join("transcript.jsonl");
    let invocation = strict_invocation(&cwd, &transcript_path, "sess-null-search-context");
    generate_context_for_test(invocation.clone(), true)?;

    let conn = crate::db::test_support::runtime_connection()?;
    let (first_suppress_count, first_data_version) = gate_row(&conn, "sess-null-search-context")?;
    assert_eq!(first_suppress_count, 0);
    assert!(first_data_version
        .as_deref()
        .is_some_and(|value| value.starts_with("v3:")));
    drop(conn);

    generate_context_for_test(invocation, true)?;

    let conn = crate::db::test_support::runtime_connection()?;
    let (second_suppress_count, second_data_version) = gate_row(&conn, "sess-null-search-context")?;
    assert_eq!(
        second_suppress_count, 1,
        "strict pre-render should suppress using the stored data_version instead of rendering again"
    );
    assert_eq!(second_data_version, first_data_version);
    Ok(())
}

#[test]
fn gate_shares_raw_sections_without_changing_either_lesson_window() -> anyhow::Result<()> {
    use crate::context::injection_gate::compute_data_version_hint;
    use crate::context::policy::{ContextLimits, ContextPolicy};
    use crate::context::render_inputs::{load_context_render_inputs_with_rows, SectionRows};
    use crate::context::types::ContextRequest;

    let dir = crate::db::test_support::ScopedTestDataDir::new("gate-raw-sections");
    let conn = crate::db::test_support::runtime_connection()?;
    let cwd = dir.path.to_string_lossy().to_string();
    let invocation = strict_invocation(&cwd, &dir.path.join("transcript.jsonl"), "raw-sections");
    let request = ContextRequest {
        cwd,
        project: invocation.project.clone(),
        session_id: invocation.session_id.clone(),
        hook_source: invocation.source.clone(),
        current_branch: None,
        host: invocation.host,
        use_colors: false,
    };
    let project = &request.project;
    let now = chrono::Utc::now().timestamp();
    for id in 1..=3 {
        super::insert_memory(
            &conn,
            id,
            project,
            None,
            "lesson",
            &format!("Lesson {id}"),
            "Verify the build",
            now,
        );
        conn.execute(
            "INSERT INTO memory_lessons (memory_id,last_reinforced_at_epoch) VALUES (?1,?2)",
            params![id, now],
        )?;
    }
    super::insert_memory(
        &conn,
        4,
        project,
        Some("style"),
        "preference",
        "Local style",
        "Use spaces",
        now,
    );
    super::insert_global_memory(
        &conn,
        5,
        "/elsewhere",
        Some("style"),
        "preference",
        "Global style",
        "Use tabs",
        now,
    );

    for (lesson_limit, candidate_fetch_limit) in [(1, 3), (3, 1), (4, 8), (0, 2)] {
        let policy = ContextPolicy::from_limits(ContextLimits {
            lesson_limit,
            candidate_fetch_limit,
            preference_global_limit: 2,
            ..Default::default()
        });
        let hint = |rows: &SectionRows| {
            compute_data_version_hint(&conn, &request, &invocation, &policy, || rows)
        };
        let prefix = SectionRows::load(&conn, &request, &policy, policy.lesson_hint_limit());
        let mut full = SectionRows::for_render(&conn, &request, &policy);
        assert_eq!(prefix.lessons.as_ref().unwrap().len(), lesson_limit.min(3));
        let expected = hint(&prefix)?;
        assert_eq!(hint(&full)?, expected);
        if lesson_limit == 1 {
            // The gate hashes only its prefix, including metadata, before filtering.
            let lessons = full.lessons.as_mut().unwrap();
            lessons[1].metadata.confidence = 0.85;
            assert_eq!(hint(&full)?, expected);
            full.lessons.as_mut().unwrap()[0].metadata.confidence = 0.91;
            assert_ne!(hint(&full)?, expected);
            full = SectionRows::for_render(&conn, &request, &policy);
        }
        // A global preference hidden by a project override still invalidates the gate.
        full.preferences.as_mut().unwrap().1[0].text = "Changed global preference".into();
        assert_ne!(hint(&full)?, expected);
        for (rows, global_text) in [(prefix, "Use tabs"), (full, "Changed global preference")] {
            let inputs =
                load_context_render_inputs_with_rows(&conn, &request, false, &policy, rows);
            assert!(
                inputs.loaded.errors.is_empty(),
                "{:?}",
                inputs.loaded.errors
            );
            assert_eq!(inputs.loaded.lessons.len(), candidate_fetch_limit.min(3));
            assert_eq!(inputs.preference_details.rendered_ids, [4]);
            assert!(inputs
                .preference_details
                .selection_drops
                .iter()
                .any(|drop| drop.memory.id == 5
                    && drop.reason == "project_topic_override"
                    && drop.memory.text == global_text));
        }
    }
    Ok(())
}
