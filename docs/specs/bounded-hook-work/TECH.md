# Bounded hook work

## Recovery

Observe (including Cursor) and Stop only handle the live input. The CLI binds
the host queues to the worker loop. Run a batch of up to eight records per
queue at startup and every minute in daemon mode. Keep targeted extraction
replay isolated. Retain singleton admission,
the existing claim/restore protocol, encrypted records, stable recovery IDs,
and the worker's provider work budget. Persist retry counts and next eligible
times with the records. Rotate the unattempted tail ahead of failed entries.
Quarantine malformed input and fifth failures in the existing dead-letter
queue. Log a failure to persist or restore. No per-claim lock file is needed
for a retry file owned exclusively by a claimant.

Keep the log lock independent of data-directory size. Check only the numbered
files the logger can produce when enforcing retention, including gaps after
a retention reduction. Keep diagnostics and current-event logging enabled.

Check for a committed live Stop before replaying older input. Scope the check
to host, project, and session, and preserve the evidence-only path. Exercise
new appends, stale claims, interrupted replay, failed live writes and duplicate
recovery. Existing extraction task retries are a separate mechanism.

## Reads and operations

Drive lessons from lesson IDs. Use indexed scoped ID sets for project
preferences, summaries, CurrentTruth peers and context reads. Keep every
eligible peer in a selected slot, including suppressed and superseded rows.
Preserve legacy ownership, aliases, suppression, deterministic sorting and
gate invalidation. Prefer exact scoring for small eligible vector sets only
when measured results agree with the existing search. Both `open_db` and
`open_db_no_migrate` advance the derived vector index. SessionStart, other
hook opens and heartbeat retirement load the extension and check schema
and policy without advancing backfill. Verify that the 10,000-row benchmark
reaches indexed search through ordinary non-migrating opens. Avoid new
indexes, global statistics changes, and stale cached context.

Share raw lesson and preference rows within one gated render. Hash the
existing v3 windows before selection, current-truth checks or poisoning
filters. A retained strict gate reads only its lesson prefix. On a miss
reuse a short result, fetching the larger render window only when that
prefix filled up. Keep independent errors visible and never persist a gate
version for partial inputs. Compare SQL counts, hashes, outputs and audit
rows on fresh, repeated and changed inputs.

Read recent memories from one ordered SQLite cursor. Limit it to 16 pages
of 32 to 256 rows each, classify one page at a time, and stop after the
first complete page satisfying the target or a short page. Preserve the
error on a full last page without enough admitted rows. Do not apply this
whole-page rule to the separate shortest-prefix hybrid ranking.

Optimize the bundled SQLite and SQLCipher engine for speed in release
builds. Keep size optimization for the rest of the binary. Compare full
hook latency and image sizes with identical sources, queries and encryption
settings. Keep the same FTS terms, BM25 weights and rank tie-breaks.

For each memory, read source commits once per linked session in descending
timestamp and ID order. Use the latest file evidence time as the SQL bound
and enforce each individual bound when matching paths. Keep the newest
matching source per file across sessions. Preserve branch rules, directory
overlap, JSON error reporting and later-change checks on anchored files.

Use the existing random 128-bit nonce alone as the opaque injection run ID.
The injection key, decision, timestamp and context hash keep their own
columns. Join by the stored ID without parsing it or rewriting older rows.
For session spend, seek successive distinct host keys in the existing
host/session index, then look up the requested session for those hosts.
Preserve the global timestamp and row ID tie-break, including older hosts.

Store `prompt-event:<event id>` on new UserPromptSubmit items. The host,
project and session columns already scope the event. A session gate key
continues to identify the whole session. In the scoped query, exclude
the current event across every accepted project prefix, including the
event alone. Treat the event ID as opaque, even when it or the project
contains a delimiter. Keep the full key on SessionStart and do not rewrite
stored rows. Measure encrypted pages including all four item indexes.

Read the five audit distributions and total in one streaming
pass over status, channel, drop reason and staleness. Count missing reasons
as `none` and missing labels as `unknown`. Preserve descending frequency
with lexical ties for the first three distributions and lexical order for
both label distributions. Memory should grow only with distinct buckets.

Read system counters once during the Database check. The remaining checks
borrow that result, including any query error. Keep their own specialized
queries on the shared read-only connection and leave the separate schema
dry-run connection alone. Check both a schema failure after the first read
and recovery before a later report. Keep all state local to one invocation.

Use the worker's existing cleanup probe for one FTS5 `merge` statement
per due probe. When the daily cleanup job is newly enqueued, a negative
page target starts consolidation across levels. Positive targets advance
ongoing merges on subsequent probes. Target 64 output pages per statement.
SQLite can finish a term past that target. Elapsed time can vary.
Leave the enqueue and cleanup transactions separate
from index maintenance. Log a failed merge and keep queue processing live.
Do not run a loop to finish the merge or store a second progress cursor.

Compare first calls on private physical copies separately from repeated
invocations and copy-on-write clones. Report process start to first output
and exit. Compare query reads on projects with and without eligible lessons.
Keep database encryption, durability, ranking and visibility unchanged.

Inspect retention eligibility using existing audit references. Report queue
age by task kind. Do not automatically delete history, change database
encryption, or start extra provider work. Compare release binaries with
separate copies of the same encrypted store, then run focused recovery,
context, retrieval, lifecycle and clean-home smoke checks.

The optional `--audit-retention` argument changes the registered signatures
of `remem cleanup` and root help. Register those replacements as staged and
record the two prior fingerprints in the retirement ledger. Existing command
lines and cleanup output are unchanged without the flag. No Rust consumer
or database migration is required. The preview checks usage, feedback and
retained Bundle references. It does not authorize deletion.
