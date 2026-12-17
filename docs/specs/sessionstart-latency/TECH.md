# SessionStart latency implementation

Status: Current contract

## Decision

Keep remem's local SQLite store, FTS5 triggers, loader, ranking, gate and audit
transaction. Reuse one connection and bounded in-memory results in a private
Unix helper. An installed MCP server or a continuously polling extraction
worker is not a prerequisite of a hooks-only installation.

* [Git fsmonitor](https://git-scm.com/docs/git-fsmonitor--daemon) and
  [Nx](https://nx.dev/docs/reference/nx-daemon) document local daemons that
  reuse work across invocations. Adapt the short local IPC path and idle
  lifecycle. Their file and project graphs cannot establish memory visibility.
* [Redis client-side caching](https://redis.io/docs/latest/develop/reference/client-side-caching/)
  tracks changes at the data owner. An extra service cannot observe remem's
  direct SQLite writes and would introduce another copy of private state.
  Use SQLite's existing commit visibility and incremental FTS index. No hosted
  data, service subscription, external code or additional license is required.
* The local baseline on a 7.35 GiB encrypted copy was 1,077 ms per warm process
  with embeddings off. Database plan selection, repeated Git probes and the
  version check dominated. The comparisons above motivate design choices only.
  They provide no performance evidence for remem.

## Reuse boundaries

Keep a single working set. Check [data_version](https://sqlite.org/pragma.html#pragma_data_version)
on the same connection, discard results after external writes and account for
changes made by the renderer itself. Expiration, lesson staleness, the UTC day,
configuration, repository identity and CLAUDE.md also matter. Recheck schema and policy
compatibility after external commits. Avoid KNN maintenance and embedding
fingerprinting in vector-disabled hooks. Reuse a ranked FTS result only for
identical query inputs. Append the session identifier to the version hash
after the shared database signals. Git resolves the initial branch and any
changes to HEAD, loose or packed refs, or repository configuration. Keep time-dependent rendering
within its exact reference second. Run admission, suppression accounting and
emission audit for the actual invocation. Never cache load failures.
Do not run expensive index rebuilds at startup or weaken durability.

The helper commits the gate and audit before replying. Read SQLite's
configured frame threshold and schedule a passive checkpoint after the
reply, allowing 50 ms for an immediate follow-up. A new request cannot
postpone the scheduled check. On macOS, share the short-lived hook's
[WAL policy](../bounded-hook-work/TECH.md). When outstanding frames grow
below the high-water mark, sample again after 750 ms while still accepting
requests. Run the checkpoint at a pause or at the limit. The first render
in a new macOS helper can advise the OS using an encrypted page list.
Keep the advisory descriptor until process exit. Avoid observing a partial
set of pages from subsequent warm reads. This keeps
the connection's synchronous setting and avoids writing back after every
emission. Check that a second connection sees the commit before checkpointing
and compare latency and checkpoint counts under both bursts and spaced calls.

Use bounded local messages in a private directory, tie reuse to the executable
and runtime settings, and retire the connection on database or key replacement.
Each request and response is one newline-terminated JSON value. Neither side
waits for a socket close to recognize a complete message.
Fallback is safe before dispatch. A lost reply after dispatch is an error.
Use the single-process path if the socket cannot be used. No new store or schema
migration is required.

## Verification

Compare fresh and repeated output and stored decisions using synthetic stores
and isolated encrypted snapshots. Include branch and policy changes, writes by
another connection, time boundaries, untrusted input, unavailable transport,
concurrent requests and helper exit. Record wall times outside the process and
hot-path timings inside it. Keep the normal Rust, hook smoke, and packaging
checks as release evidence.
