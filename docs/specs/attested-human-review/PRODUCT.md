# Attested Human Review — Product Contract

Status: Current contract; implemented for remem 0.7.17 (unreleased)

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

Human review outranks automatic promotion, **only when remem can tie the
approval to something the person actually said.** People do not run an
interactive review terminal; they talk to their agent. The human signal remem
already captures is the user's own message, recorded by the host's
`UserPromptSubmit` hook as a `user_prompt_submit` captured event. Unattested
approvals keep today's treatment.

## Behavior

- An agent shows the user one or more candidates in the conversation. When the
  user confirms ("记下来", "yes, keep those"), the agent approves each candidate
  and cites the captured event id of that user message:
  `remem review approve <id> --confirmed-by-event <event_id>` (and the same
  field on the MCP/HTTP approve routes).
- remem records the approval as chat-confirmed only when the cited event is a
  `user_prompt_submit` event in the candidate's project, was created after the
  candidate, and the approval happens within 2 hours of that message. One user
  message may confirm at most 20 candidates; further approvals citing it fail.
  A citation that fails any check rejects the approval with the exact reason;
  approving without a citation still works and is recorded as unattested.
- In G2, a chat-confirmed approval may satisfy the 0.80 confidence check in
  place of the numeric score. Nothing else is relaxed: provenance must still
  resolve to captured events, validity start must exist, topic-keyed mutable
  types still need state identity, and lifecycle, suppression, and
  injection-time poisoning checks still apply. G2 re-verifies the citation at
  read time; if the event is gone (cleanup, retention) the proof is gone.
- The proof belongs to the approved content. If a later write (Dream merge,
  consolidation, edit, recovery) replaces the memory, the proof no longer
  applies and the row falls back to ordinary G2.
- Batch approval never carries a citation. Existing approvals, including the
  10-27..29 batch, are not backfilled and stay unattested.
- `remem doctor` and `remem status` report approved candidates split by
  attestation, so the size of the unattested population is visible.

## Non-goals

- Proving identity or intent. A cited message shows the user said something in
  that project at that time, not which candidates they meant. The 2-hour window
  and the per-message cap bound misuse; they do not prevent an agent from citing
  an unrelated message. remem records the citation so it can be audited.
- Resisting deliberate forgery. An agent running as the user can invoke the
  hook binary and insert a fake `user_prompt_submit` event. This contract
  raises the bar for ordinary agent behavior and leaves an audit trail; it does
  not defend against an agent that sets out to deceive.
- Requiring the candidate text to appear earlier in the transcript. Tool output
  capture is lossy (read-only shell output is dropped), so that check would
  reject real confirmations.
- Changing the 0.80 floor, the summary gate, or GH-1105.

## Acceptance

- Approving with a valid cited user message produces an admitted memory
  despite confidence 0.74, when every other G2 check passes.
- Citing a non-user event, another project's message, a message older than the
  candidate, a message more than 2 hours before the approval, or a message
  already cited by 20 approvals is rejected with a specific reason and no state
  change.
- Approvals without a citation, and batch approvals, stay unattested and G2
  still excludes them at 0.74.
- Removing the cited event voids the proof on the next read.
- An attested memory rewritten by a later route loses the proof.
- A row failing any non-confidence check stays excluded even when attested.
- No existing row changes classification after the migration.
