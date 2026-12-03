# Attested Human Review — Product Contract

Status: Current contract (spec; implementation pending)

Refs #1153.

## Problem

G2 admits a memory into live context only when its confidence is at least 0.80
(`legacy-unverified-context/`). Summary-derived candidates are emitted at 0.74,
and the one exemption (GH-1105) covers exact receipt-backed **automatic**
summary promotion. Manual approvals are excluded from that proof on purpose:
remem records the approver as `$REMEM_REVIEW_ACTOR` or `$USER`, and any agent
running under the user's account can call `remem review approve <id>` or the
local HTTP approve route. A recorded actor does not show that a person looked.

That exclusion is correct for automated approvals. On one real store, 20,221
candidates were approved between 2026-10-27 16:04 and 10-29 08:45 UTC, each in
its own second, about 7 seconds apart, without pause for ~40 hours. Those rows
are, and should remain, excluded. But the same rule means a memory a person
actually read and approved has no more standing than one nobody reviewed.

## Decision

Human review outranks automatic promotion, **only when remem can attest that a
person performed it.** Unattested approvals keep today's treatment.

## Behavior

- A single-candidate approval made in an interactive terminal, where the
  reviewer is shown the candidate and retypes its id to confirm, is recorded as
  human-attested.
- Everything else is recorded as unattested: batch approval, the HTTP and web
  console routes, MCP, and any CLI call whose stdin or stdout is not a terminal
  (which covers agent shells such as Claude Code and Codex). A non-interactive
  `approve` keeps working exactly as today; it just carries no attestation.
- In G2, a human-attested approval may satisfy the 0.80 confidence check in
  place of the numeric score. Nothing else is relaxed: provenance must still
  resolve to captured events, validity start must exist, topic-keyed mutable
  types still need state identity, and lifecycle, suppression, and
  injection-time poisoning checks still apply.
- The proof belongs to the approved content. If a later write (Dream merge,
  consolidation, edit, recovery) replaces the memory, the proof no longer
  applies and the row falls back to ordinary G2.
- Existing approvals, including the 10-27..29 batch, are not backfilled and stay
  unattested. Re-reviewing them is a separate, interactive follow-up, never a
  bulk operation (consistent with the #674 non-goal).
- `remem doctor` and `remem status` report approved candidates split by
  attestation, so the size of the unattested population is visible.

## Non-goals

- Proving identity. Attestation shows an interactive terminal and a typed
  confirmation, not who typed it. An agent that drives a pseudo-terminal can
  defeat it; the contract raises the bar for ordinary agent shells and records
  what happened, it does not claim more.
- Attesting web-console approvals in v1. A browser click is as reachable by
  browser automation as an HTTP call; a stronger console proof needs its own
  design.
- Changing the 0.80 floor, the summary gate, or GH-1105.

## Acceptance

- An interactive single approval with the correct retyped id produces an
  admitted memory despite confidence 0.74, when every other G2 check passes.
- The same approval with a mistyped id is not recorded (no state change).
- Non-TTY CLI, batch, HTTP, and MCP approvals produce unattested rows that G2
  still excludes at 0.74.
- An attested memory rewritten by a later route loses the proof.
- A row failing any non-confidence check stays excluded even when attested.
- No existing row changes classification after the migration.
