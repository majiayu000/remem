# Attested Human Review — Technical Contract

Status: Current contract; implemented for remem 0.7.17 (unreleased)

Refs #1153. Product contract: `PRODUCT.md`. Extends `legacy-unverified-context/`
(G2) with one confidence proof arm, parallel to the GH-1105 summary proof.

## Schema

Migration `v097_candidate_review_attestation.sql`:

```sql
ALTER TABLE memory_candidates ADD COLUMN review_attestation TEXT;
ALTER TABLE memory_candidates ADD COLUMN review_confirmation_event_id INTEGER
    REFERENCES captured_events(id);
CREATE INDEX IF NOT EXISTS idx_memory_candidates_confirmation_event
    ON memory_candidates(review_confirmation_event_id)
    WHERE review_confirmation_event_id IS NOT NULL;
```

`review_attestation` is `NULL` (unattested, every existing row) or
`chat_confirmation_v1`. Unknown values fail closed to unattested. The migration
writes no data; no row's classification changes.

## Capture

`ReviewMeta` gains `confirmation_event_id: Option<i64>`. Single-candidate
approve paths accept it: CLI `remem review approve <id> --confirmed-by-event
<event_id>`, the MCP approve tool, and the HTTP approve/safe-approve request
body (`confirmed_by_event`). `approve_batch` does not accept it.

Before the candidate is promoted, in the same transaction, the approval checks
the cited event and aborts with a specific error (no state change) unless all
hold:

1. `captured_events.id = event_id` exists with
   `event_type = 'user_prompt_submit'`.
2. Its `project_id` resolves to the candidate's target project (through
   `project_alias` filter values, as other project-scoped readers do).
3. `captured_events.created_at_epoch >= memory_candidates.created_at_epoch`.
4. `now - captured_events.created_at_epoch <= 7200`.
5. Fewer than 20 candidates already have
   `review_confirmation_event_id = event_id` and
   `review_attestation = 'chat_confirmation_v1'`.

On success the same `UPDATE` that writes `review_actor`, `reviewed_at_epoch`,
`review_action_source`, `review_batch_id`, and `review_reason` also writes
`review_attestation = 'chat_confirmation_v1'` and
`review_confirmation_event_id`. Approvals without a citation write `NULL` for
both, as today. Acknowledged-pattern approvals may carry a citation; the
poisoning acknowledgement is still recorded separately and the G2 arm requires
no quarantine/acknowledgement fields (below), so they stay excluded.

Errors name the failed rule: `confirmation_event_missing`,
`confirmation_event_not_user_prompt`, `confirmation_event_wrong_project`,
`confirmation_event_before_candidate`, `confirmation_event_expired`,
`confirmation_event_cap_reached`.

## G2 proof arm

In `truth::classify_memories`, rows classified `ConfidenceBelowFloor` are
already batched for the GH-1105 summary verifier. A second read-only verifier,
`chat_confirmation_confidence_proofs(conn, ids)`, runs on the rows the summary
verifier did not prove. A memory is proven when all hold:

- `memories.source_candidate_id` references a candidate with
  `review_status = 'approved'`, `review_attestation = 'chat_confirmation_v1'`,
  `review_action_source = 'single'`, `review_batch_id IS NULL`, and no
  quarantine or acknowledgement fields set.
- The cited `captured_events` row still exists, is `user_prompt_submit`, and
  satisfies rules 2 and 3 above (the 2-hour and cap rules are approval-time
  rules and are not re-evaluated).
- The memory's latest `memory_activation_requests` receipt has
  `route_kind = 'candidate_promotion'`, `actor_kind = 'operator'`, references
  that candidate, and its `result_sha256` equals the current memory payload
  hash. Any later write by another route breaks the match and voids the proof.
- `memories.confidence` equals the candidate confidence (no rescoring).

A proven row is reclassified with `human_confirmation_proof = true`, which
replaces only the numeric confidence comparison in `classify_row`. Provenance
resolution, validity start, mutable state identity, lifecycle precedence, and
the downstream suppression and poisoning gates are unchanged. No new stable
reason is added for the admitted case (`current_eligible`); the excluded case
keeps `legacy_unverified_confidence_below_floor`.

The verifier reads in chunks of at most 900 ids, has no process-global cache,
and fails closed to the ordinary G2 result when it cannot establish an exact
proof. SQL errors propagate like the summary verifier's.

## Agent guidance

The remem skill/plugin instructions tell agents: show the candidate text to the
user, approve only after an explicit confirmation in the user's own message, and
cite that message's captured event id. `remem review list` and the MCP pending
list print the most recent `user_prompt_submit` event id for the current session
so the agent does not have to look it up.

## Observability

`remem status` and `remem doctor` add counts of approved candidates by
`review_attestation` and of active memories admitted through this proof.
`remem why <id>` names the proof arm and the cited event id when it applies.

## Tests

- Valid citation: attested, admitted at confidence 0.74.
- Each rejection rule (missing, wrong type, wrong project, before candidate,
  expired, cap reached): approval fails with that error, candidate still
  pending.
- No citation, `approve_batch`, acknowledged-pattern approve: not admitted at
  0.74.
- Cited event deleted after approval: proof void on next classification.
- Attested memory rewritten by Dream merge or recovery: proof void.
- Attested but missing validity start, with dangling evidence, or a topic-keyed
  decision lacking state identity: still excluded.
- Migration on a fixture copy: zero classification changes.

## Implementation notes

- The citation column is declared `REFERENCES captured_events(id) ON DELETE
  SET NULL`, like the other `captured_events` references, so event cleanup is
  never blocked by a citation. A deleted event clears the citation and the
  verifier fails closed on the next read, as the Behavior section requires.
- `approve_batch` rejects a citation with
  `confirmation_event_batch_unsupported` instead of dropping it silently.
- remem has no MCP approve or pending-list tool today, so the citation is
  accepted on the CLI and HTTP routes only; adding MCP review tools is a
  separate change.
- `remem review list` reads the current session from `CLAUDE_CODE_SESSION_ID`
  (Claude Code) or `CODEX_THREAD_ID` (Codex) and says so when neither is set.
- `remem status` reports the counts under `review_queue.attestation`;
  `remem doctor` appends them to the Review queue check.
- The new `--confirmed-by-event` flag changes the `remem review approve` and
  `remem review help` CLI identities. The new `confirmed_by_event` request
  field changes the shared `src/api` wire catalog that every REST handler hash
  includes, so 65 published REST identities change while the router hash stays
  the same. All of these are recorded in `retired_surfaces` of
  `docs/specs/GH969/surface-manifest.json`, as #934 and #1149 did. The routes
  themselves remain; the only wire change is the added optional field.

## Rollout

No gate mode: the arm only admits rows approved with a citation after the
release. Rollback is the previous binary; the extra columns are ignored by
older readers.
