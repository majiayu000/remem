# Attested Human Review — Technical Contract

Status: Current contract (spec; implementation pending)

Refs #1153. Product contract: `PRODUCT.md`. Extends `legacy-unverified-context/`
(G2) with one confidence proof arm, parallel to the GH-1105 summary proof.

## Schema

Migration `v097_candidate_review_attestation.sql`:

```sql
ALTER TABLE memory_candidates ADD COLUMN review_attestation TEXT;
```

Allowed values: `NULL` (unattested, the default for every existing row) and
`interactive_tty_v1`. Unknown values fail closed to unattested. The migration
writes no data; no row's classification changes.

## Capture

`ReviewMeta` gains `attestation: Option<ReviewAttestation>`. The same `UPDATE`
that writes `review_actor`, `reviewed_at_epoch`, `review_action_source`,
`review_batch_id`, and `review_reason` writes `review_attestation`, so the
decision and its attestation commit atomically with the candidate promotion and
its activation receipt.

Only `remem review approve <id>` without `--acknowledge-*` flags can produce
`interactive_tty_v1`, and only when all hold:

1. `std::io::stdin().is_terminal()` and `std::io::stdout().is_terminal()`.
2. remem prints the candidate id, type, scope, topic key, and full text, then
   reads one line from the terminal.
3. The trimmed line equals the decimal candidate id.

A mismatched or empty line aborts with an error and no state change. When
either stream is not a terminal, approval proceeds as today with
`attestation = None`; no prompt is shown, so scripts and agent shells keep their
current behavior. Acknowledged-pattern approvals stay unattested in v1 because
they already override a poisoning finding.

These routes always write `None`: `approve_batch`, the HTTP approve handlers in
`src/api/handlers/candidate_review.rs` (including safe approve), MCP, Dream, and
`user_review`. `edit` followed by an attested `approve` is attested; the
attestation covers the edited text that was displayed.

## G2 proof arm

In `truth::classify_memories`, rows classified `ConfidenceBelowFloor` are
already batched for the GH-1105 summary verifier. A second read-only verifier,
`human_review_confidence_proofs(conn, ids)`, runs on the rows the summary
verifier did not prove. A memory is proven when all hold:

- `memories.source_candidate_id` references a candidate with
  `review_status = 'approved'`, `review_attestation = 'interactive_tty_v1'`,
  `review_action_source = 'single'`, `review_batch_id IS NULL`, and no
  quarantine or acknowledgement fields set.
- The memory's latest `memory_activation_requests` receipt has
  `route_kind = 'candidate_promotion'`, `actor_kind = 'operator'`, references
  that candidate, and its `result_sha256` equals the current memory payload
  hash. Any later write by another route breaks the match and voids the proof.
- `memories.confidence` equals the candidate confidence (no rescoring).

A proven row is reclassified with `human_review_confidence_proof = true`, which
replaces only the numeric confidence comparison in `classify_row`. Provenance
resolution, validity start, mutable state identity, lifecycle precedence, and
the downstream suppression and poisoning gates are unchanged. A new stable
reason is not added for the admitted case (it is `current_eligible`); the
excluded case keeps `legacy_unverified_confidence_below_floor`.

The verifier reads in chunks of at most 900 ids, has no process-global cache,
and fails closed to the ordinary G2 result when its query cannot establish an
exact proof. SQL errors propagate like the summary verifier's.

## Observability

`remem status` and `remem doctor` add counts of approved candidates by
`review_attestation` (`interactive_tty_v1`, unattested), and of active memories
admitted through the human-review proof. `remem why <id>` names the proof arm
when it applies.

## Tests

- TTY approval with the correct id: attested, admitted at confidence 0.74.
- TTY approval with a wrong or empty id: error, candidate still pending.
- Non-TTY CLI, `approve_batch`, HTTP approve, safe approve, acknowledged-pattern
  approve: `review_attestation IS NULL`, row excluded at 0.74.
- Attested memory then rewritten by Dream merge or recovery: proof void.
- Attested memory missing validity start, with dangling evidence, or with a
  topic-keyed decision lacking state identity: still excluded.
- Migration on a fixture copy: zero classification changes.
- TTY detection is injected behind a small trait so tests do not need a real
  terminal; the production impl is `IsTerminal`.

## Rollout

No gate mode: the arm only admits rows that did not exist before the release.
Rollback is the previous binary; the extra column is ignored by older readers.
