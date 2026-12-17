use anyhow::Result;

use crate::{api, context, db, doctor, install, mcp, worker};

use super::actions::{
    run_admin, run_archive, run_audit_scope, run_backfill_embeddings, run_backfill_entities,
    run_cleanup, run_commit, run_config, run_current_state, run_dream, run_dream_backfill,
    run_embedding, run_encrypt, run_export, run_governance, run_graph_review, run_import,
    run_ingest_sessions_cli, run_memory_action, run_merge_preferences, run_model, run_pending,
    run_preferences, run_procedures, run_project_action, run_raw, run_reroute, run_review,
    run_rules, run_search, run_show, run_status, run_timeline, run_usage, run_user, run_why,
    run_workstreams, GovernanceCliRequest, RerouteCliRequest,
};
#[cfg(feature = "eval")]
use super::actions::{
    run_bench, run_eval, run_eval_associative_baseline, run_eval_capacity, run_eval_coding_bench,
    run_eval_e2e, run_eval_extraction, run_eval_gates, run_eval_governance,
    run_eval_graph_decision, run_eval_local, run_eval_provider_comparison, run_eval_weight_grid,
};
use super::cwd::resolve_cwd_arg;
use super::types::{Cli, Commands, ContextGateAction, DoctorAction, RulesAction};

#[path = "actions/context_gate.rs"]
mod context_gate;
use context_gate::run_context_gate_status;

pub(super) async fn run_cli(cli: Cli) -> Result<()> {
    if matches!(
        cli.command,
        Commands::Context { .. }
            | Commands::SessionInit { .. }
            | Commands::Observe { .. }
            | Commands::Summarize { .. }
    ) {
        crate::runtime_config::hook::enter_hook_runtime_mode();
    }
    match cli.command {
        Commands::CheckpointWal => db::hook_wal::checkpoint()?,
        Commands::Context {
            cwd,
            session_id,
            host,
            color,
            debug,
            force,
            gate,
        } => {
            crate::hook_cli::run_context(cwd, session_id, host, color, debug, force, gate).await?;
        }
        Commands::ContextPlan(args) => super::actions::run_context_plan(args)?,
        Commands::ContextGate { action } => match action {
            ContextGateAction::Status {
                project,
                session,
                limit,
                json,
            } => run_context_gate_status(project.as_deref(), session.as_deref(), limit, json)?,
        },
        Commands::Config { action } => run_config(action)?,
        Commands::Model { action } => run_model(action).await?,
        Commands::Embedding { action } => run_embedding(action)?,
        Commands::Reranker { action } => super::actions::run_reranker(action)?,
        Commands::SessionInit { host } => {
            crate::hook_cli::run_session_init(host).await?;
        }
        Commands::Observe { host } => {
            crate::hook_cli::run_observe(host).await?;
        }
        Commands::Summarize { host, profile } => {
            crate::hook_cli::run_summarize(host, profile).await?;
        }
        Commands::Worker(args) => {
            if let Some(range_id) = args.replay_range_id {
                let profile = args
                    .profile
                    .as_deref()
                    .ok_or_else(|| anyhow::anyhow!("exact replay worker requires --profile"))?;
                worker::run_exact_replay(
                    range_id,
                    args.acknowledge_quarantine,
                    args.include_archived,
                    profile,
                )
                .await?;
            } else {
                worker::run_with_hook_recovery(args.once, 2000, recover_hook_spills).await?;
            }
        }
        Commands::Mcp => mcp::run_mcp_server().await?,
        Commands::Install {
            target,
            hooks_only,
            repair,
            dry_run,
        } => install::install(target, dry_run, hooks_only, repair)?,
        Commands::Uninstall { target, dry_run } => install::uninstall(target, dry_run)?,
        Commands::Cleanup {
            dry_run,
            json,
            archived_failures,
            audit_retention,
        } => run_cleanup(dry_run, json, archived_failures, audit_retention)?,
        Commands::DreamBackfill(args) => run_dream_backfill(args)?,
        Commands::SyncMemory { cwd } => {
            let cwd = resolve_cwd_arg(cwd);
            let project = db::project_from_cwd(&cwd);
            let conn = db::open_db()?;
            context::claude_memory::sync_to_claude_memory(&conn, &cwd, &project)?;
        }
        Commands::Preferences { action } => run_preferences(action)?,
        Commands::Rules { action } => {
            if should_skip_rules_action(&action, crate::hook_cli::remem_hooks_disabled()) {
                return Ok(());
            }
            run_rules(action)?;
        }
        Commands::User { action } => run_user(action)?,
        Commands::Memory { action } => run_memory_action(action)?,
        Commands::Project { action } => run_project_action(action)?,
        Commands::Pending { action } => run_pending(action)?,
        Commands::Review { action } => run_review(action)?,
        Commands::GraphReview { action } => run_graph_review(action)?,
        Commands::Procedures { action } => run_procedures(action)?,
        Commands::Govern {
            project,
            action,
            acknowledge_pattern,
            reason,
            actor,
            query,
            memory_type,
            status,
            limit,
            offset,
            from_file,
            read_stdin,
            confirm_destructive,
            dry_run,
            json,
            ids,
        } => run_governance(GovernanceCliRequest {
            project: project.as_deref(),
            action,
            acknowledge_pattern: acknowledge_pattern.as_deref(),
            reason: reason.as_deref(),
            actor: actor.as_deref(),
            query: query.as_deref(),
            memory_type: memory_type.as_deref(),
            status: status.as_deref(),
            limit,
            offset,
            from_file: from_file.as_deref(),
            read_stdin,
            confirm_destructive,
            dry_run,
            json,
            ids: &ids,
        })?,
        Commands::AuditScope {
            project,
            limit,
            json,
        } => run_audit_scope(project.as_deref(), limit, json)?,
        Commands::Reroute {
            refs,
            ids,
            owner_scope,
            owner_key,
            target_project,
            clear_target_project,
            topic_domain,
            context_class,
            confidence,
            reason,
            confirm,
            dry_run,
            json,
        } => run_reroute(RerouteCliRequest {
            refs: &refs,
            ids: &ids,
            owner_scope: &owner_scope,
            owner_key: &owner_key,
            target_project: target_project.as_deref(),
            clear_target_project,
            topic_domain: topic_domain.as_deref(),
            context_class: context_class.as_deref(),
            confidence,
            reason: reason.as_deref(),
            confirm,
            dry_run,
            json,
        })?,
        Commands::Archive {
            refs,
            ids,
            reason,
            confirm,
            dry_run,
            json,
        } => run_archive(&refs, &ids, reason.as_deref(), confirm, dry_run, json)?,
        Commands::MergePreferences {
            project,
            dry_run,
            confirm,
            json,
        } => run_merge_preferences(project.as_deref(), dry_run, confirm, json)?,
        Commands::Usage {
            project,
            days,
            weeks,
        } => run_usage(project.as_deref(), days, weeks)?,
        Commands::Status { json, share } => run_status(json, share)?,
        Commands::Doctor {
            action,
            json,
            quiet,
        } => match action {
            Some(DoctorAction::Memory(args)) => {
                let project = crate::log::without_file_logging(|| {
                    args.project
                        .unwrap_or_else(|| db::project_from_cwd(&resolve_cwd_arg(args.cwd)))
                });
                doctor::run_memory_diagnostic(
                    doctor::MemoryDiagnosticOptions {
                        project,
                        query: args.query,
                        host: args.host,
                        session_id: args.session_id,
                        source_root: args.source_root,
                        injection_run_id: args.injection_run_id,
                    },
                    json,
                    quiet,
                )?;
            }
            Some(DoctorAction::Truth(args)) => {
                let project = args
                    .project
                    .unwrap_or_else(|| db::project_from_cwd(&resolve_cwd_arg(args.cwd)));
                let outcome = doctor::run_truth_doctor(doctor::TruthDoctorOptions {
                    project,
                    branch: args.branch,
                    as_of_epoch: args.as_of_epoch,
                    subject: args.subject,
                    json,
                    quiet,
                })?;
                let code = outcome.exit_code();
                if code != 0 {
                    std::process::exit(code);
                }
            }
            None => {
                let outcome = doctor::run_doctor(doctor::DoctorOptions { json, quiet })?;
                let code = outcome.exit_code();
                if code != 0 {
                    std::process::exit(code);
                }
            }
        },
        Commands::Search {
            query,
            project,
            memory_type,
            limit,
            offset,
            branch,
            include_stale,
            include_suppressed,
            multi_hop,
            explain,
            json,
        } => run_search(
            &query,
            project.as_deref(),
            memory_type.as_deref(),
            limit,
            offset,
            branch.as_deref(),
            include_stale,
            include_suppressed,
            multi_hop,
            explain,
            json,
        )?,
        Commands::Current {
            state_key,
            project,
            memory_type,
            owner_scope,
            owner_key,
            as_of_epoch,
            json,
        } => run_current_state(
            &state_key,
            project.as_deref(),
            owner_scope.as_deref(),
            owner_key.as_deref(),
            memory_type.as_deref(),
            as_of_epoch,
            json,
        )?,
        Commands::Raw { action } => run_raw(action)?,
        Commands::Timeline { action } => run_timeline(action)?,
        Commands::Workstreams { action } => run_workstreams(action)?,
        Commands::Commit { action } => run_commit(action)?,
        Commands::Show { id, json } => run_show(id, json)?,
        Commands::Why {
            id,
            project,
            branch,
        } => run_why(id, project.as_deref(), branch.as_deref())?,
        #[cfg(feature = "eval")]
        Commands::Bench { action } => run_bench(action).await?,
        #[cfg(feature = "eval")]
        Commands::Eval { dataset, k, json } => run_eval(&dataset, k, json)?,
        #[cfg(feature = "eval")]
        Commands::EvalE2e {
            k,
            json,
            keep_data_dir,
        } => run_eval_e2e(k, json, keep_data_dir).await?,
        #[cfg(feature = "eval")]
        Commands::EvalGovernance { k, json } => run_eval_governance(k, json)?,
        #[cfg(feature = "eval")]
        Commands::EvalExtraction(args) => {
            run_eval_extraction(&args.corpus, &args.baseline, args.json, args.check_baseline)?
        }
        #[cfg(feature = "eval")]
        Commands::EvalProviderComparison(args) => run_eval_provider_comparison(args)?,
        #[cfg(feature = "eval")]
        Commands::EvalGraphDecision(args) => {
            run_eval_graph_decision(&args.dataset, args.k, &args.json_out, args.json)?
        }
        #[cfg(feature = "eval")]
        Commands::EvalAssociativeBaseline(args) => {
            run_eval_associative_baseline(&args.dataset, args.k, &args.json_out, args.json)?
        }
        #[cfg(feature = "eval")]
        Commands::EvalCapacity(args) => run_eval_capacity(args)?,
        #[cfg(feature = "eval")]
        Commands::EvalWeightGrid(args) => {
            run_eval_weight_grid(&args.dataset, args.k, &args.json_out, args.json)?
        }
        #[cfg(feature = "eval")]
        Commands::EvalGates(args) => run_eval_gates(
            &args.baseline,
            &args.thresholds,
            &args.golden_dataset,
            args.json_out.as_deref(),
            args.json,
            args.simulate_golden_regression,
            args.simulate_capacity_regression,
        )?,
        #[cfg(feature = "eval")]
        Commands::EvalCodingBench(args) => run_eval_coding_bench(*args).await?,
        #[cfg(feature = "eval")]
        Commands::EvalLocal => run_eval_local()?,
        Commands::BackfillEntities => run_backfill_entities()?,
        Commands::BackfillEmbeddings { limit, batch_size } => {
            run_backfill_embeddings(limit, batch_size)?
        }
        Commands::Encrypt { rekey_raw } => run_encrypt(rekey_raw)?,
        Commands::Api { port } => api::run_api_server(port).await?,
        Commands::Dream {
            project,
            profile,
            dry_run,
        } => {
            run_dream(project.as_deref(), profile.as_deref(), dry_run).await?;
        }
        Commands::Admin { action } => run_admin(action)?,
        Commands::Import {
            action,
            pack,
            dry_run,
        } => {
            let project = pack
                .as_ref()
                .map(|_| db::project_from_cwd(&resolve_cwd_arg(None)));
            run_import(action, pack.as_deref(), dry_run, project.as_deref())?;
        }
        Commands::IngestSessions { roots, since, json } => {
            let summary = run_ingest_sessions_cli(&roots, since.as_deref(), json)?;
            let code = summary.exit_code();
            if code != 0 {
                std::process::exit(code);
            }
        }
        Commands::Export(args) => {
            let project = args
                .project
                .as_deref()
                .map(str::to_string)
                .unwrap_or_else(|| db::project_from_cwd(&resolve_cwd_arg(None)));
            run_export(args, &project)?;
        }
    }

    Ok(())
}

fn recover_hook_spills(conn: &rusqlite::Connection) {
    if let Err(error) = crate::observe::replay_spilled_capture_events(conn) {
        crate::log::error(
            "worker",
            &format!("capture spill recovery failed: {error:#}"),
        );
    }
    if let Err(error) = crate::summarize::replay_summary_spills(conn) {
        crate::log::error("worker", &format!("Stop spill recovery failed: {error:#}"));
    }
}

fn should_skip_rules_action(action: &RulesAction, hooks_disabled: bool) -> bool {
    hooks_disabled && matches!(action, RulesAction::Eval { .. })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_hooks_skip_only_internal_rule_evaluation() {
        let eval = RulesAction::Eval { host: None };
        let list = RulesAction::List { project: None };

        assert!(should_skip_rules_action(&eval, true));
        assert!(!should_skip_rules_action(&eval, false));
        assert!(!should_skip_rules_action(&list, true));
    }

    #[test]
    fn worker_recovers_stop_even_when_the_observe_queue_is_unreadable() -> anyhow::Result<()> {
        let _dir = db::test_support::ScopedTestDataDir::new_offline("worker-recover-spills");
        let conn = db::open_db()?;
        let data = db::data_dir();
        std::fs::create_dir(data.join("capture-spill.jsonl"))?;
        let line = crate::db::spill_crypto::encode_json_line(&serde_json::json!({
            "version": 2,
            "input": serde_json::json!({"session_id":"worker-recovery","cwd":data}).to_string(),
            "host":"codex-cli", "profile":null, "db_error":"busy", "created_at_epoch":1,
        }))?;
        let path = data.join("summary-hook-spill.jsonl");
        std::fs::write(&path, line)?;
        recover_hook_spills(&conn);
        assert!(data.join("capture-spill.jsonl").is_dir());
        assert!(!path.exists());
        recover_hook_spills(&conn);
        let count: i64 = conn.query_row(
            "SELECT count(*) FROM captured_events
             WHERE event_type='session_stop' AND session_id='worker-recovery'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(count, 1);
        Ok(())
    }
}
