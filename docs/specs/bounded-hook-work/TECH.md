# Bounded hook work

## SessionStart storage

The hook entrypoint sets one process-wide flag in runtime configuration.
Context rendering, storage and embedding deadlines read this policy without
depending on the hook adapter. An ordinary CLI, worker or checkpoint child
starts with it unset.

The [SessionStart helper](../sessionstart-latency/TECH.md) keeps its own
connection, cache and passive checkpoint schedule. Open that connection
without vector maintenance. The helper reuses the resolved branch and
computes fingerprints on its own connection. Read lesson and preference rows lazily so a valid helper fingerprint
can suppress a repeat before querying either section. Share ordered reads
between a precheck and a render when the fingerprint needs rebuilding. Restrict input reuse to the helper's
existing project, host, branch, file, time and database validity checks.
Append the session identity to each fingerprint and always run the gate.
Discard cached reads on errors or local quarantine writes.

The standalone path owns its connection and may overlap the branch probe,
advisory reads and gate work. Both paths sample only their first render. Never close an advisory file descriptor while
a persistent connection to the same database is live. The independent
checkpoint process below serves short-lived hook connections. Neither
checkpoint mechanism acknowledges or retries a hook on the other's behalf.

Use a connection-local busy handler for hook writes. SQLite's default
retry delay grows to 100 ms and can repeatedly miss short gaps between
worker transactions. Request up to 2 ms of sleep per retry and measure
elapsed time with a monotonic clock. Reset the five-second budget when SQLite
starts a new wait. A timeout returns the ordinary busy error. Leave
read-only connections, the worker and maintenance commands on the
standard SQLite timeout. Compare repeated short transactions, a held
writer and an uncontended run. Verify capture, duplicate suppression,
audit ordering and progress of both writers.

Use SQLite's connection-scoped NO_CKPT_ON_CLOSE on short-lived gated SessionStart and
live hook connections. Keep encrypted WAL commits and synchronous mode.
Ordinary connections retain normal close behavior and automatic checkpoints.
On hook open, inspect uncheckpointed frames with wal_checkpoint(NOOP).
At 128 or more outstanding frames, request one nonblocking PASSIVE checkpoint
from the same executable after the hook has released its connections and
before the normal 1,000-frame threshold. Isolate all standard streams.
Throttle launches per database. No migration, AI work or capture runs in the
helper. On macOS the first write to a cloned file can block unrelated file
opens. Keep the WAL index available between closely spaced commands by
leaving one idle helper connection open without a read transaction.
Sample outstanding frames with NOOP every 750 ms. A single unchanged
sample is common between adjacent hooks. Start a ten-second quiet window
at the first positive count, resetting it on each increase. Measure elapsed
time with a monotonic clock. End the wait on a drop, no debt, ten quiet
seconds, or 65,536 pending frames (256 MiB at 4 KiB per page, plus headers).
Use the current frame count even after SQLite recycles a large WAL file.
Exercise a request 900 ms after crossing the threshold on both cloned
and independent copies. Verify the next request can finish before writeback
and a fresh reader sees committed data throughout the pause.
Only while a helper owns the exclusive lock and the outstanding count
is below that mark, disable automatic checkpoints on the individual
macOS hook connection. If the helper exits or debt reaches the mark,
new connections keep SQLite's 1,000-frame automatic checkpoint. A
transaction can cross the mark between probes. Readers can pin frames,
so this bounds deferral, not the physical file size. Test sustained
growth, pressure, helper exit and reader pins independently.
Contention and launch failures leave normal SQLite recovery in place.
Test visibility from a fresh connection and an explicit checkpoint. Measure
first access separately from repeated starts, including the checkpoint
threshold and subsequent prompts.

For macOS context processes only, observe page numbers through SQLite's
PCACHE2 interface. Delegate every page request to SQLite unchanged. Record
only bounded page positions from full reads. Use bounded, encrypted hint
files in the existing data directory. Run the Git branch probe alongside
OS read-ahead and database open. Dispatch read-ahead without joining it on
the query path and stop requesting ranges after 50 ms. Keep one reference
to the advisory descriptor until process exit, after SQLite closes. Closing a
second descriptor earlier could release the process's Unix file locks.
Join the branch probe before rendering a result or error. No page
contents, rendered output or freshness decisions are cached. Positions can
become irrelevant after database writes or a checkpoint. Keep an existing
hint while at least 99% of both block sets overlap. Atomically replace a
changed hint without a durability sync. Losing this disposable file on a
crash costs a cold read. Keep normal file and directory syncs for durable
state. Discard unusable hints, and let ordinary
SQLCipher reads determine every result. Test a fresh
file with and without prior access history, a database edit, a strict repeat,
and malformed hints. Keep advisory work out of unrelated binaries and tests.

For a full standalone macOS hook render without a precomputed gate version, compute
the v3 fingerprint on a scoped read-only connection alongside retrieval.
Use the same lesson and preference rows in both operations. Collect both
sets of page offsets. Compare the primary connection's SQLite data_version
and total_changes before loading those rows and after both reads finish.
On an intervening write, omit the fingerprint so the next strict request
renders again. Never reuse the secondary connection for rendering, writing
or acknowledgement. A strict precheck with a stored version stays serial.

Build the main crate and bundled SQLite for throughput while preserving
the size profile for other dependencies. Compare release sizes and alternate
the binaries on identical encrypted snapshots. Require matching output,
candidate order and gate decisions.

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

For prompt keyword matches, check the outer memory lookup as well as the
three project indexes that supply candidate IDs. The outer query must fetch
those IDs by rowid. Scanning every repository through the ownership index
before matching text can read the entire store even when all three inner
lookups use indexes. Preserve the full owner checks and recency order.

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

Keep the session-qualified UserPromptSubmit key on every candidate.
A reader continuing the same conversation uses this prefix to find earlier
injections. Pass the opaque event ID directly to the retry exclusion query
and qualify it for each accepted project alias. Never parse an event ID out
of a composite string. Compare the next turn after switching binaries in
either direction and verify that a retry still sees its own candidates.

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
