# Bounded hook work

## Decision

Keep local encrypted storage and quality checks. Let the existing worker recover
historical capture and Stop failures. Use project-selective reads to reduce
SessionStart and prompt latency. Preserve automatic capture, LLM extraction,
current-truth checks, provenance and attribution.

## Acceptance

- A new event is recorded or durably spilled on its own merits. A backlog,
  missing historical transcript, or corrupt spill cannot block the live hook.
  Writing a diagnostic must not enumerate all historical spill files.
- The worker recovers transient failures after restart. Persistent failures are
  visible and quarantined with the protected payload intact. A newer live Stop
  wins for the same host, project and session. Commit evidence remains usable.
- Context text, ordering, scope, invalidation, and audit dispositions must
  agree on the same inputs, including positive and empty recall. Only adopt
  a different vector execution path if it preserves retrieval quality.
- Hook reads leave vector backfill to ordinary connections. Opening a
  current store without migrations must still advance the bounded backfill.
- Operators can see which older dropped candidates could be summarized and
  how the extraction backlog is distributed. Keep historical data intact
  pending an explicit retention decision.

Measure full hook wall time and compare tail latency on identical isolated
stores. Reject changes that lose evidence or turn latency goals into silent
omissions. Revisit storage architecture only if measured I/O or contention
remains a limiting factor after narrowing the work.
