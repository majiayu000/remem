# Bounded hook work

## Decision

Keep local encrypted storage and quality checks. Let the existing worker recover
historical capture and Stop failures. Use project-selective reads to reduce
SessionStart and prompt latency. Preserve automatic capture, LLM extraction,
current-truth checks, provenance and attribution.

## Acceptance

- Keep the private Unix SessionStart helper for eligible vector-disabled
  hooks. Verify both the first connection and reuse against direct hooks,
  including a write from a different connection, a duplicate session and
  a switch of host or project. Each new session retains its own gate and
  audit. An unavailable helper cannot prevent a direct read.

- Measure first output, complete output and process exit for a fresh
  SessionStart, including the last connection closing on an encrypted copy.
  Target 200 ms at p95 without omitting eligible context or acknowledgement
  of committed capture and audit writes. A later process must see these
  writes even if the main database file has not yet been checkpointed.
- The next prompt and capture must not be forced to checkpoint that WAL
  on close. Local maintenance must not schedule extraction or contact a
  model. A slow reader must not cause a process launch per event.
- On macOS, let a live helper defer writeback through a burst of hook
  calls, including bursts lasting more than 30 seconds. A gap of a second
  between hooks still belongs to the same burst. Allow ten quiet seconds
  before writing back. Pressure takes priority over the quiet period.
  An idle or failed helper must not leave automatic maintenance disabled
  for subsequent hooks. A reused, mostly empty WAL must count as such.
- A hook writing between short worker transactions must have a chance to
  acquire the lock during brief gaps. Keep the existing five-second busy
  budget per lock conflict and report a real timeout. Never skip a capture,
  inject a stale decision or drop audit rows to shorten a wait.
- A repeat visit to a project may advise the OS to prefetch encrypted
  ranges when a new helper starts or a standalone hook runs. Start retrieval without waiting for advisory reads to finish.
  Run normal SQL, ranking, poisoning checks, expiration checks and
  versioning even with an out-of-date, corrupt or missing read hint.
- A new event is recorded or durably spilled on its own merits. A backlog,
  missing historical transcript, or corrupt spill cannot block the live hook.
  Writing a diagnostic must not enumerate all historical spill files.
- The worker recovers transient failures after restart. Persistent failures are
  visible and quarantined with the protected payload intact. A newer live Stop
  wins for the same host, project and session. Commit evidence remains usable.
- Context text, ordering, scope, invalidation, and audit dispositions must
  agree on the same inputs, including positive and empty recall. Only adopt
  a different vector execution path if it preserves retrieval quality.
- Within one SessionStart, version checks and rendering must agree on
  the original ordered lessons and preferences, including suppressed
  candidates. A strict repeat must keep its smaller lesson read. Do not carry a gate decision or
  session identity into the next invocation.
- Hook reads leave vector backfill to ordinary connections. Opening a
  current store without migrations must still advance the bounded backfill.
- Operators can see which older dropped candidates could be summarized and
  how the extraction backlog is distributed. Keep historical data intact
  pending an explicit retention decision.
- A long run of ineligible recent memories must not require a new sort for
  each page. Keep the entire final page, including evidence for rejected
  candidates, and report scan exhaustion.
- Checking a memory with many cited files must preserve each file's own
  evidence time, project, session and branch. A later overlapping change
  must still trigger verification before trust.
- Reduce redundant storage for new audits while retaining every candidate,
  decision, reason and bundle link. Session spend must find the latest policy
  across all recorded hosts without scanning unrelated sessions.
- A prompt retry may receive its own candidates again. A different turn in
  the same host, session and project (including an alias) must still respect
  earlier injections, including when the next prompt uses another binary.
  All items in a prompt run share the session-qualified event identity.
  Keep SessionStart gate identity and historical audit records intact.
- Audit totals, status, channel, reason and staleness breakdowns must agree
  with the same set of items, including missing values and tied counts.
  The diagnostic must not sort the entire audit history in memory.
- Use one set of system counters for the checks in each doctor report.
  Preserve the individual checks and their error details. A new report
  must read the current data even if the previous query failed.
- The worker may consolidate the memory full-text index in small steps.
  A live hook must never perform that maintenance. Keep search matches,
  scores and ordering intact during changes and across worker restarts.

Measure full hook wall time and compare tail latency on identical isolated
stores. Reject changes that lose evidence or turn latency goals into silent
omissions. Revisit storage architecture only if measured I/O or contention
remains a limiting factor after narrowing the work.
