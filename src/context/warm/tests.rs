use super::*;
use crate::context::host::HostKind;
use crate::context::render::generate_context_output_for_test;
use crate::context::tests::{insert_memory, insert_session_summary};
use crate::db::test_support::{runtime_connection, ScopedTestDataDir};

pub(super) fn request(dir: &ScopedTestDataDir) -> ContextInvocation {
    let cwd = dir
        .path
        .canonicalize()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    ContextInvocation {
        project: cwd.clone(),
        cwd,
        session_id: Some("warm-1".into()),
        transcript_path: None,
        source: Some("Startup".into()),
        host: HostKind::CodexCli,
        use_colors: false,
        debug: false,
        force: false,
        gate_mode: Some("strict".into()),
    }
}

#[test]
fn warm_render_keeps_gate_writes_and_sees_new_content() -> Result<()> {
    let dir = ScopedTestDataDir::new("warm-render");
    let writer = runtime_connection()?;
    let invocation = request(&dir);
    let now = chrono::Utc::now().timestamp();
    insert_session_summary(
        &writer,
        &invocation.project,
        "Test Rust hook latency",
        Some("Measured SessionStart"),
        now,
    );
    let mut session = Session::open()?;
    let first = session.render(invocation.clone())?;
    assert!(!first.is_empty());
    assert!(session.cache.as_ref().unwrap().version.is_some());
    assert!(session.render(invocation.clone())?.is_empty());
    assert!(ACTIVE.take().is_none());
    let mut other = invocation.clone();
    other.session_id = Some("warm-2".into());
    let second = session.render(other.clone())?;
    assert_eq!(first, second);
    let counts: (i64,i64,i64) = writer.query_row(
        "SELECT sum(emit_count),sum(suppress_count),count(DISTINCT data_version) FROM context_injections",
        [], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?;
    assert_eq!(counts, (2, 1, 2));
    let runs: i64 = writer.query_row(
        "SELECT count(DISTINCT session_id) FROM context_injection_items i JOIN context_bundle_audits USING(injection_run_id)",
        [], |r| r.get(0))?;
    assert_eq!(runs, 2);

    let saved_version = || {
        writer.query_row(
            "SELECT data_version FROM context_injections WHERE session_id='warm-1'",
            [],
            |r| r.get::<_, String>(0),
        )
    };
    let old_version = saved_version()?;
    insert_memory(
        &writer,
        1,
        &invocation.project,
        Some("rust-toolchain"),
        "preference",
        "Use the stable Rust toolchain",
        "Use stable Rust to compile the local hooks.",
        now,
    );
    // Strict mode still suppresses a changed hash for the existing session.
    assert!(session.render(invocation)?.is_empty());
    assert_ne!(saved_version()?, old_version);
    other.session_id = Some("warm-3".into());
    let updated = session.render(other.clone())?;
    assert_ne!(updated, first);
    assert!(updated.contains("stable Rust"), "{updated}");
    other.session_id = Some("inline".into());
    assert_eq!(updated, generate_context_output_for_test(other, true)?);
    Ok(())
}

#[test]
fn strict_repeat_reuses_version_before_reading_either_section() -> Result<()> {
    let dir = ScopedTestDataDir::new("warm-sections");
    let _writer = runtime_connection()?;
    let invocation = request(&dir);
    let mut session = Session::open()?;
    let request = crate::context::types::ContextRequest {
        cwd: invocation.cwd.clone(),
        project: invocation.project.clone(),
        session_id: invocation.session_id.clone(),
        hook_source: invocation.source.clone(),
        current_branch: session.branch(&invocation),
        host: invocation.host,
        use_colors: invocation.use_colors,
    };
    let policy = crate::context::host::resolve_profile(request.host).default_policy()?;
    session.render(invocation.clone())?;
    ACTIVE.set(session.cache.take());
    let hit = crate::context::injection_gate::pre_render_context_gate(
        &session.conn,
        &invocation,
        &request,
        &policy,
        false,
    );
    discard();
    assert!(hit.decision.is_some());
    assert!(
        hit.rows.is_none(),
        "warm repeats should not reload raw sections"
    );
    let cold = crate::context::injection_gate::pre_render_context_gate(
        &session.conn,
        &invocation,
        &request,
        &policy,
        false,
    );
    assert!(cold.rows.is_some());
    assert_eq!(hit.data_version, cold.data_version);
    Ok(())
}

#[test]
fn broken_store_cannot_reuse_a_previous_success() -> Result<()> {
    let dir = ScopedTestDataDir::new("warm-error");
    let writer = runtime_connection()?;
    let invocation = request(&dir);
    let mut session = Session::open()?;
    session.render(invocation.clone())?;
    writer.execute("DROP TABLE memory_lessons", [])?;
    let output = session.render(invocation)?;
    assert!(!output.is_empty());
    assert!(session.cache.is_none());
    let suppressed: i64 =
        writer.query_row("SELECT suppress_count FROM context_injections", [], |r| {
            r.get(0)
        })?;
    assert_eq!(suppressed, 0);
    Ok(())
}

#[test]
fn reuse_stops_at_expiry_branch_host_and_local_file_changes() -> Result<()> {
    let dir = ScopedTestDataDir::new("warm-keys");
    let conn = runtime_connection()?;
    let invocation = request(&dir);
    let now = chrono::Utc::now().timestamp();
    insert_memory(
        &conn,
        1,
        &invocation.project,
        None,
        "decision",
        "Expiry",
        "Limited lifetime",
        now,
    );
    conn.execute(
        "UPDATE memories SET expires_at_epoch=?1 WHERE id=1",
        [now + 60],
    )?;
    let main = Some("main".to_owned());
    let new_cache = || -> Result<Cache> {
        let mut cache = Cache::refresh(None, &conn, &invocation, &main)?;
        cache.version = Some(([1; 32], sha2::Sha256::default()));
        Ok(cache)
    };
    let cache = new_cache()?;
    assert!(cache.until <= now + 60);
    let mut expired = Cache::refresh(Some(cache), &conn, &invocation, &main)?;
    assert!(expired.version.is_some());
    expired.until = now;
    assert!(Cache::refresh(Some(expired), &conn, &invocation, &main)?
        .version
        .is_none());
    assert!(
        Cache::refresh(Some(new_cache()?), &conn, &invocation, &None)?
            .version
            .is_none()
    );
    let mut other = invocation.clone();
    other.host = HostKind::ClaudeCode;
    assert!(Cache::refresh(Some(new_cache()?), &conn, &other, &main)?
        .version
        .is_none());
    let previous = new_cache()?;
    std::fs::write(dir.path.join("CLAUDE.md"), "project-specific instructions")?;
    assert!(Cache::refresh(Some(previous), &conn, &invocation, &main)?
        .version
        .is_none());
    ACTIVE.set(Some(new_cache()?));
    remember_fts_hits("Rust", &["lesson"], 5, &[WeightedRankedHit::rank_only(42)]);
    assert_eq!(fts_hits("Rust", &["lesson"], 5).unwrap()[0].id, 42);
    assert!(fts_hits("Rust", &[], 5).is_none());
    assert!(fts_hits("Rust", &["lesson"], 6).is_none());
    assert!(fts_hits("other", &["lesson"], 5).is_none());
    discard();
    assert!(fts_hits("Rust", &["lesson"], 5).is_none());
    Ok(())
}

#[test]
fn packed_git_refs_can_be_reused_until_the_worktree_changes() -> Result<()> {
    let dir = ScopedTestDataDir::new("warm-worktree");
    let _conn = runtime_connection()?;
    let invocation = request(&dir);
    let git = |args: &[&str]| -> Result<()> {
        let result = std::process::Command::new("git")
            .args(args)
            .current_dir(&dir.path)
            .output()?;
        anyhow::ensure!(
            result.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        Ok(())
    };
    git(&["init", "-b", "primary"])?;
    git(&[
        "-c",
        "user.name=fixture",
        "-c",
        "user.email=fixture@example.invalid",
        "-c",
        "commit.gpgsign=false",
        "commit",
        "--allow-empty",
        "-m",
        "fixture",
    ])?;
    git(&["config", "extensions.worktreeConfig", "true"])?;
    git(&["pack-refs", "--all", "--prune"])?;
    let mut session = Session::open()?;
    assert_eq!(session.branch(&invocation).as_deref(), Some("primary"));
    assert!(session
        .branch
        .as_ref()
        .is_some_and(|k| k.loose.is_none() && k.packed.is_some()));
    assert_eq!(session.branch(&invocation).as_deref(), Some("primary"));
    git(&["checkout", "-b", "changed"])?;
    assert_eq!(session.branch(&invocation).as_deref(), Some("changed"));
    git(&["checkout", "--detach"])?;
    assert_eq!(session.branch(&invocation), None);
    git(&["checkout", "primary"])?;
    git(&[
        "config",
        "--worktree",
        "core.worktree",
        invocation.cwd.as_str(),
    ])?;
    assert_eq!(session.branch(&invocation).as_deref(), Some("primary"));
    assert!(session.branch.is_none());
    Ok(())
}
