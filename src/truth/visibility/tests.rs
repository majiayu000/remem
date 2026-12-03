use super::*;

/// Holds the shared process env lock while overriding the gate mode, so
/// these tests cannot race other env-sensitive tests in the same binary.
struct GateModeEnv {
    _lock: crate::runtime_config::TestEnvGuard,
    previous: Option<String>,
}

impl GateModeEnv {
    fn set(value: Option<&str>) -> Self {
        let lock = crate::runtime_config::ENV_LOCK
            .lock()
            .expect("env lock should acquire");
        let previous = std::env::var(CURRENT_CONTEXT_GATE_ENV).ok();
        apply(value);
        Self {
            _lock: lock,
            previous,
        }
    }
}

impl Drop for GateModeEnv {
    fn drop(&mut self) {
        apply(self.previous.take().as_deref());
    }
}

fn apply(value: Option<&str>) {
    match value {
        Some(value) => unsafe { std::env::set_var(CURRENT_CONTEXT_GATE_ENV, value) },
        None => unsafe { std::env::remove_var(CURRENT_CONTEXT_GATE_ENV) },
    }
}

fn row() -> Row {
    Row {
        status: "active".into(),
        memory_type: "bugfix".into(),
        topic_key: None,
        source_candidate_id: Some(1),
        evidence_event_ids: Some("[2]".into()),
        source_trust_class: Some("local_tool_output".into()),
        confidence: Some(0.9),
        valid_from_epoch: Some(10),
        valid_to_epoch: None,
        expires_at_epoch: None,
        state_key_id: None,
        lesson_has_proof: false,
        candidate_has_proof: true,
        direct_evidence_resolves: true,
        state_key_resolves: true,
        summary_confidence_proof: false,
        human_confirmation_proof: false,
    }
}
#[test]
fn unknown_proof_fails_closed() {
    let mut value = row();
    value.confidence = None;
    assert_eq!(
        classify_row(&value, 20).reason.as_str(),
        "legacy_unverified_confidence_missing"
    );
}
#[test]
fn lifecycle_precedes_proof_and_current_rows_survive() {
    assert!(classify_row(&row(), 20).current_context_eligible);
    let mut value = row();
    value.status = "quarantined".into();
    value.source_candidate_id = None;
    assert_eq!(
        classify_row(&value, 20).classification,
        MemoryVisibilityClass::Quarantined
    );
}

#[test]
fn lifecycle_collision_order_and_future_validity_are_stable() {
    let mut value = row();
    value.status = "superseded".into();
    value.expires_at_epoch = Some(20);
    assert_eq!(
        classify_row(&value, 20).classification,
        MemoryVisibilityClass::Expired
    );
    value.expires_at_epoch = None;
    value.valid_from_epoch = Some(21);
    assert_eq!(
        classify_row(&value, 20).reason,
        MemoryVisibilityReason::StatusSuperseded
    );
    value.status = "active".into();
    assert_eq!(
        classify_row(&value, 20).reason,
        MemoryVisibilityReason::ValidityNotYetStarted
    );
}
#[test]
fn direct_user_proof_preserves_compatibility() {
    let mut value = row();
    value.source_trust_class = Some("user_prompt".into());
    value.source_candidate_id = None;
    value.evidence_event_ids = None;
    value.confidence = None;
    value.valid_from_epoch = None;
    assert!(classify_row(&value, 20).current_context_eligible);
}

#[test]
fn direct_user_preference_with_writer_state_identity_is_current() {
    let mut value = row();
    value.memory_type = "preference".into();
    value.topic_key = Some("manual-formatting".into());
    value.state_key_id = None;
    value.source_trust_class = Some("user_prompt".into());
    value.source_candidate_id = None;
    value.evidence_event_ids = None;
    value.confidence = None;
    value.valid_from_epoch = None;
    assert!(classify_row(&value, 20).current_context_eligible);
}

#[test]
fn shadow_mode_admits_legacy_unverified_but_never_relaxes_lifecycle() -> Result<()> {
    let conn = Connection::open_in_memory()?;
    crate::migrate::run_migrations(&conn)?;
    // id=1 is excluded only for missing provenance; id=2 is quarantined.
    conn.execute(
        "INSERT INTO memories
         (id, project, title, content, memory_type, created_at_epoch,
          updated_at_epoch, status, source_trust_class)
         VALUES (1, '/repo', 'legacy', 'body', 'bugfix',
                 1, 1, 'active', 'local_tool_output')",
        [],
    )?;
    conn.execute(
        "INSERT INTO memories
         (id, project, title, content, memory_type, created_at_epoch,
          updated_at_epoch, status, source_trust_class)
         VALUES (2, '/repo', 'poisoned', 'body', 'bugfix',
                 1, 1, 'quarantined', 'user_prompt')",
        [],
    )?;

    let _guard = GateModeEnv::set(Some("shadow"));

    let legacy = admit_for_current_context(&conn, 1, 2)?;
    assert!(
        legacy.current_context_eligible,
        "shadow mode must admit legacy-unverified rows so injection can be measured"
    );
    assert_eq!(
        legacy.classification,
        MemoryVisibilityClass::LegacyUnverified,
        "shadow mode must preserve the real classification for reporting"
    );
    assert!(legacy.admitted_by_shadow_mode());

    let quarantined = admit_for_current_context(&conn, 2, 2)?;
    assert!(
        !quarantined.current_context_eligible,
        "shadow mode must not relax the quarantine security boundary"
    );
    assert!(!quarantined.admitted_by_shadow_mode());

    // classify_* reports the unmodified truth regardless of gate mode.
    assert!(!classify_memory(&conn, 1, 2)?.current_context_eligible);

    let batched = admit_many_for_current_context(&conn, &[1, 2], 2)?;
    assert!(batched[&1].current_context_eligible);
    assert!(!batched[&2].current_context_eligible);
    Ok(())
}

#[test]
fn gate_mode_defaults_to_enforce_for_unset_and_unknown_values() {
    for value in [None, Some("yes-please-disable"), Some("off"), Some("")] {
        let _guard = GateModeEnv::set(value);
        assert_eq!(
            current_context_gate_mode(),
            CurrentContextGateMode::Enforce,
            "only the documented 'shadow' value may relax the gate, got {value:?}"
        );
    }
    let _shadow = GateModeEnv::set(Some(" shadow "));
    assert_eq!(
        current_context_gate_mode(),
        CurrentContextGateMode::Shadow,
        "surrounding whitespace should not defeat the documented value"
    );
}

#[test]
fn batch_classification_matches_single_rows_and_marks_missing() -> Result<()> {
    let conn = Connection::open_in_memory()?;
    crate::migrate::run_migrations(&conn)?;
    conn.execute(
        "INSERT INTO memories
         (id, project, title, content, memory_type, created_at_epoch,
          updated_at_epoch, status, source_trust_class)
         VALUES (1, '/repo', 'direct user', 'body', 'bugfix',
                 1, 1, 'active', 'user_prompt')",
        [],
    )?;
    conn.execute(
        "INSERT INTO memories
         (id, project, title, content, memory_type, created_at_epoch,
          updated_at_epoch, status, source_trust_class)
         VALUES (2, '/repo', 'legacy', 'body', 'bugfix',
                 1, 1, 'active', 'local_tool_output')",
        [],
    )?;

    let classifications = classify_memories(&conn, &[1, 2, 99, 1], 2)?;

    assert_eq!(classifications.len(), 3);
    assert_eq!(classifications[&1], classify_memory(&conn, 1, 2)?);
    assert!(classifications[&1].current_context_eligible);
    assert_eq!(
        classifications[&2],
        classify_memory(&conn, 2, 2)?,
        "batch and single-row paths must agree on excluded rows"
    );
    assert_eq!(
        classifications[&2].reason,
        MemoryVisibilityReason::ProvenanceMissing
    );
    assert_eq!(
        classifications[&99].reason,
        MemoryVisibilityReason::RowMissing
    );
    assert!(!classifications[&99].current_context_eligible);
    Ok(())
}

#[test]
fn auto_promoted_candidate_is_valid_writer_proof() -> Result<()> {
    let conn = Connection::open_in_memory()?;
    crate::migrate::run_migrations(&conn)?;
    conn.execute(
        "INSERT INTO memories
         (id, project, title, content, memory_type, created_at_epoch,
          updated_at_epoch, status, source_trust_class)
         VALUES (1, '/repo', 'automatic capture', 'body', 'bugfix',
                 1, 1, 'active', 'local_tool_output')",
        [],
    )?;
    crate::truth::test_support::seed_current_memory_proof(&conn, 1)?;
    conn.execute(
        "UPDATE memory_candidates SET review_status = 'auto_promoted'
         WHERE id = (SELECT source_candidate_id FROM memories WHERE id = 1)",
        [],
    )?;
    assert!(classify_memory(&conn, 1, 2)?.current_context_eligible);
    Ok(())
}

#[test]
fn dangling_candidate_and_event_references_fail_closed() -> Result<()> {
    let conn = Connection::open_in_memory()?;
    crate::migrate::run_migrations(&conn)?;
    conn.execute(
        "INSERT INTO memories
         (id, project, title, content, memory_type, created_at_epoch,
          updated_at_epoch, status, source_candidate_id, confidence, valid_from_epoch)
         VALUES (1, '/repo', 'dangling candidate', 'body', 'bugfix',
                 1, 1, 'active', 999, 0.9, 1)",
        [],
    )?;
    conn.execute(
        "INSERT INTO memories
         (id, project, title, content, memory_type, created_at_epoch,
          updated_at_epoch, status, evidence_event_ids, confidence, valid_from_epoch)
         VALUES (2, '/repo', 'dangling event', 'body', 'bugfix',
                 1, 1, 'active', '[999]', 0.9, 1)",
        [],
    )?;

    for id in [1, 2] {
        let visibility = classify_memory(&conn, id, 2)?;
        assert_eq!(
            visibility.reason,
            MemoryVisibilityReason::ProvenanceMalformed
        );
        assert!(!visibility.current_context_eligible);
    }
    Ok(())
}

#[test]
fn syntactically_malformed_candidate_and_direct_evidence_fail_closed() -> Result<()> {
    let conn = Connection::open_in_memory()?;
    crate::migrate::run_migrations(&conn)?;
    conn.execute(
        "INSERT INTO memory_candidates
         (id, scope, memory_type, topic_key, text, evidence_event_ids, confidence,
          risk_class, review_status, created_at_epoch, updated_at_epoch)
         VALUES (1, 'project', 'bugfix', 'malformed-proof', 'candidate', 'not-json', 0.9,
                 'low', 'accepted', 1, 1)",
        [],
    )?;
    conn.execute(
        "INSERT INTO memories
         (id, project, title, content, memory_type, created_at_epoch,
          updated_at_epoch, status, source_candidate_id)
         VALUES (1, '/repo', 'bad candidate evidence', 'body', 'bugfix',
                 1, 1, 'active', 1)",
        [],
    )?;
    conn.execute(
        "INSERT INTO memories
         (id, project, title, content, memory_type, created_at_epoch,
          updated_at_epoch, status, evidence_event_ids, confidence, valid_from_epoch)
         VALUES (2, '/repo', 'bad direct evidence', 'body', 'bugfix',
                 1, 1, 'active', 'not-json', 0.9, 1)",
        [],
    )?;

    for id in [1, 2] {
        let visibility = classify_memory(&conn, id, 2)?;
        assert_eq!(
            visibility.reason,
            MemoryVisibilityReason::ProvenanceMalformed
        );
        assert!(!visibility.current_context_eligible);
    }
    Ok(())
}

#[test]
fn chat_confirmation_proof_replaces_only_the_numeric_confidence_check() {
    let mut value = row();
    value.confidence = Some(0.74);
    assert_eq!(
        classify_row(&value, 20).reason,
        MemoryVisibilityReason::ConfidenceBelowFloor
    );
    value.human_confirmation_proof = true;
    assert!(classify_row(&value, 20).current_context_eligible);

    let mut missing_start = value.clone();
    missing_start.valid_from_epoch = None;
    assert_eq!(
        classify_row(&missing_start, 20).reason,
        MemoryVisibilityReason::ValidityStartMissing
    );

    let mut dangling = value.clone();
    dangling.candidate_has_proof = false;
    assert_eq!(
        classify_row(&dangling, 20).reason,
        MemoryVisibilityReason::ProvenanceMalformed
    );

    let mut mutable = value.clone();
    mutable.memory_type = "decision".into();
    mutable.topic_key = Some("attested-decision".into());
    assert_eq!(
        classify_row(&mutable, 20).reason,
        MemoryVisibilityReason::MutableStateIdentityMissing
    );

    let mut non_finite = value.clone();
    non_finite.confidence = Some(f64::NAN);
    assert_eq!(
        classify_row(&non_finite, 20).reason,
        MemoryVisibilityReason::ConfidenceBelowFloor
    );

    let mut quarantined = value;
    quarantined.status = "quarantined".into();
    assert_eq!(
        classify_row(&quarantined, 20).classification,
        MemoryVisibilityClass::Quarantined
    );
}
