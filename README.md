# remem: Local-first memory for Claude Code and OpenAI Codex

[![MCP Toplist](https://mcptoplist.com/badge/io.github.majiayu000%2Fremem.svg)](https://mcptoplist.com/server/io.github.majiayu000%2Fremem)

> Stop re-explaining your project every new coding-agent session.

Language: **English** | [简体中文](README.zh-CN.md)

`remem` automatically captures, distills, searches, and injects engineering
memory across Claude Code and OpenAI Codex CLI sessions. Decisions,
bug-fix rationale, project patterns, and preferences stay available through
hooks, MCP, CLI, and a localhost REST API.

[![CI](https://github.com/majiayu000/remem/actions/workflows/ci.yml/badge.svg)](https://github.com/majiayu000/remem/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/majiayu000/remem?sort=semver)](https://github.com/majiayu000/remem/releases/latest)
[![crates.io](https://img.shields.io/crates/v/remem-ai)](https://crates.io/crates/remem-ai)
[![npm](https://img.shields.io/npm/v/%40remem-ai%2Fremem)](https://www.npmjs.com/package/@remem-ai/remem)
[![License MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)

![Remem recall demo showing a new session picking up an earlier bug fix](assets/remem-recall-demo.gif)

*A new Claude Code session recalls the earlier root cause, commit, and open
TODO with memory citations and no re-explaining.*

## DeepSeek Harness

The optional [DSH adapter](plugins/dsh-remem/README.md) injects project context
and captures live prompts, assistant text, and tools using the existing CLI.
The published `@remem-ai/dsh-remem@0.1.0` package targets DSH 0.2.1-rc.5
and Cordis 4.0.5. Its DSH peers are exact, so the DSH plugin manager rejects it
on any other DSH version, including newer 0.2.2 prereleases, and upgrading DSH
disables it; keep DSH pinned at 0.2.1-rc.5. Use remem 0.7.0 or later, the first
release with DSH host support; see the adapter README for
installation and the remaining host limitations.
Assistant-only claims remain available for review and cannot auto-promote without
independent supporting evidence. Snapshot updates and removals are appended after
`step/start`, as the session invariant published with DSH 0.2.0-rc.2 requires; remem preparation failures retain uncommitted prompts for an
explicit retry, while cancellation leaves durable capture available to flush.
Recovery across unload lasts until the in-flight remem callback exits; while
loaded, `agent/error` also recovers later preparation failures. Host `prepareCall`
runs after `agent/request` returns: after unload, failure can lose claimed input,
while success still commits once without remem capture. Reload does not recover
lost input or import events committed while unloaded. Oversized prompts, assistant
messages, turn summaries and tool observations retain bounded evidence with explicit
omissions before core redaction. Arbitrary DSH tool names retain their provenance
but are external evidence; their names alone never authorize automatic promotion.

## What remem gives you

- Automatic session capture and background LLM distillation.
- Project-scoped recall across Claude Code and Codex using one local store.
- Searchable decisions, bug fixes, architecture notes, preferences, and raw
  session evidence.
- Source attribution, staleness labels, suppression, review queues, and
  injection audits.
- SQLite with SQLCipher encryption by default for fresh installs; the key file
  lives next to the database (see [Security and privacy](#security-and-privacy)).
- MCP, CLI, and authenticated localhost REST access from one Rust runtime.

remem prioritizes memory quality. Automatic capture is the primary path;
manual `save_memory` calls supplement it when a decision needs to be recorded
immediately.

## Install in five minutes

### Homebrew

```bash
brew install majiayu000/tap/remem
"$(brew --prefix remem)/bin/remem" install --target codex
```

Use `--target claude` for Claude Code. `--target all` configures every known
host, including Cursor where its v1 renderer is supported.

### Standalone installer

```bash
curl -fsSL https://raw.githubusercontent.com/majiayu000/remem/main/install.sh | env REMEM_NO_CONFIG=1 sh
~/.local/bin/remem install --target codex
```

### npm or Cargo

```bash
npm install -g @remem-ai/remem
# or
cargo install remem-ai --bin remem

remem install --target codex
```

Codex installation, detection, doctor, uninstall, transcript scanning and
default native-memory import all honor `CODEX_HOME`; the default is
`~/.codex`. Set it to an absolute directory before running these commands
to select another Codex profile. Empty or relative overrides fail visibly
before installation writes. Unrelated profile files stay untouched.

GitHub Releases: prebuilt binaries for macOS and Linux on x64/arm64, with
published checksums. Use one canonical `remem` executable on `PATH`;
`remem doctor` warns when hooks and terminals resolve different copies.

For channel-specific upgrades, platform boundaries, PATH drift, and manual
install notes, read the [installation and upgrade guide](docs/installation.md).
The broader [documentation guide](docs/README.md) links plugin and operational
material.

## Verify the installation

Restart the selected coding agent, then run:

```bash
remem doctor
remem status
remem search "last decision"
```

A healthy Claude Code or Codex installation injects relevant project memory at
SessionStart and queues durable session distillation at Stop. Codex also uses
`UserPromptSubmit` to capture each prompt and surface compact optional memory
candidates. `remem doctor` checks the schema, encryption key, database, hooks,
MCP registration, worker, and common install-path drift.
Its diagnostics do not create the data directory or write or rotate log files;
findings and stderr warnings remain visible, and existing log health is inspected.

On Unix, Claude Code and Codex SessionStart hooks with
`embeddings.provider = "off"` can reuse a local helper. It keeps one database
connection and the most recent retrieval in memory, then exits after five idle
minutes. It uses `.context.sock` inside the private data directory. Other
writers invalidate cached results. Each session still runs its own injection
gate and records its own audit. If the helper is unavailable, the hook runs
in the calling process.

On macOS, a new helper or an in-process SessionStart can use recorded disk
locations to read encrypted pages ahead of time. These optional `context-pages-*` files follow the
database encryption policy. They contain no memory text or rendered context.
Every result still comes from the current database. The first visit to a
project may take longer while remem learns which pages it uses.

When a worker is writing, hooks retry the lock frequently to catch short
gaps between transactions. A lock conflict can still delay a hook by up to
five seconds before SQLite reports the busy error.

Committed hook writes can remain in `remem.db-wal` after the last hook exits.
The Unix SessionStart helper checkpoints its own connection after replying.
On macOS, the helper and the background process for short-lived hooks wait
for ten quiet seconds after WAL growth. They attempt a passive checkpoint
sooner if another writer reduces the outstanding work or the count reaches
65,536 frames. Long-running readers can delay writeback. Keep the database
and its sidecars together. Use `remem admin backup` for a consistent backup.
Copying the main file alone can miss recent commits.

Repository contributors can verify duplicate SessionStart suppression with the
[isolated executable smoke fixture](scripts/ci/smoke_sessionstart_context_gate.sh).

For a focused, read-only view of current-memory truth:

```bash
remem doctor truth --cwd .
```

### Why wasn't something remembered?

Use one read-only report to follow capture, extraction, review, current validity,
and the latest recorded context run:

```bash
remem doctor memory "original phrase" --cwd .
remem doctor memory --host codex-cli --source-root local \
  --project PROJECT_KEY --session-id SESSION_ID --json
```

Copy the exact selector from `remem raw sessions --json`. Use
`--injection-run-id RUN_ID` to inspect a specific destination context emission.
The source session and destination context run are distinct. Each evidence
source is bounded at 20 rows; omitted evidence is marked. Terminal output shows
retained source/status counts and three samples per source; `--json` includes
all retained evidence. A missing match or
per-item audit is **unknown**, not proof that capture failed or a guessed drop
reason. Query discovery combines raw search with literal stored-text matches;
try an original phrase or the exact session when a paraphrase finds no evidence.
See the [diagnosis contract](docs/specs/memory-diagnosis/PRODUCT.md).

Remem helps an Agent continue work; Refine helps people inspect and reuse
knowledge; agent-sessions parses native source formats. Refine consumes Remem's
existing session references, content fingerprints and commit/session links
instead of collecting another transcript copy.

## Host support

| Capability | Claude Code | Codex CLI | Cursor v1 |
|---|---|---|---|
| MCP memory tools | Yes | Yes | Yes on macOS/Linux |
| SessionStart injection | Yes | Yes | Not supported |
| Automatic session memory | Yes | Yes, Stop-based and low-noise | Not enabled by the v1 installer |
| Tool-event capture | Installed hooks | No high-frequency Bash hook by default | Runtime command exists; no installed hook |
| Compiled command-rule enforcement | Optional warn/block on Bash | Not supported | Not supported |
| Windows | Supported | Supported | Not supported |

Cursor's v1 installer registers MCP only. The verified `observe` and
`summarize` runtime commands exist, but `remem install --target cursor` does
not install automatic capture hooks or SessionStart injection.

The repository also includes a Codex plugin wrapper. See
[plugins/remem/README.md](plugins/remem/README.md) for local plugin runtime and
explicit hook activation instructions.

## Why use remem alongside built-in memory

Built-in `MEMORY.md`, `CLAUDE.md`, and agent instruction files are ideal for a
small set of stable facts that should always be visible. remem covers the
engineering history that is too large, dynamic, or evidence-heavy to maintain
by hand.

| Need | Built-in files | remem |
|---|---|---|
| Stable project rules | Excellent | Supported |
| Evolving context | Handwritten instructions; Claude Code auto memory also writes notes | Hook-driven session capture and background distillation |
| Search older rationale | Limited by loaded text | Curated and raw search |
| Branch, time, and staleness handling | Manual | Built in |
| Provenance and injection audit | Git history | Database-backed audit |
| Review, suppression, and lifecycle governance | Manual edits | First-class commands |

[Claude Code auto memory](https://code.claude.com/docs/en/memory) already saves
notes automatically. The distinction is the memory surface and its evidence,
retrieval, and lifecycle controls, rather than automatic persistence alone.

Use both. Keep concise rules in native files and let remem retain the long tail
of decisions, failures, evidence, and changing project state.

The broader ecosystem comparison lives in the dated
[memory-tool survey](docs/research/claude-memory-mcp-ecosystem-2026-03.md).

## How it works

```text
Claude Code / Codex hooks
          |
          v
append-only captured_events ledger
          |
          v
coalesced background extraction and session rollup
          |
          v
governed candidates -> curated memories + workstreams + raw archive
          |
          v
FTS, entity, temporal, vector, graph, and optional local rerank retrieval
          |
          v
budgeted, source-attributed SessionStart context
```

Hooks return quickly after durable capture or queueing. Background workers
perform extraction, candidate governance, compression, retrieval enrichment,
and lifecycle cleanup. MCP, CLI, REST, and SessionStart share the same local
store and governance model, but apply surface-specific eligibility policies.
Explicit search is an inspection and recovery surface, so it may return
labeled `legacy_unverified` memories; default SessionStart and CurrentTruth
exclude those rows and record the reason.

The worker also consolidates the memory full-text index incrementally.
It starts a merge when it schedules daily cleanup and advances it at most
once per minute in the daemon. A one-shot worker takes at most one step.
SQLite retains merge progress between runs. Hooks never run this maintenance.

When a tool or Stop event cannot be saved, the hook writes a protected
spill record. The next `remem worker --once` or running daemon recovers up
to eight records from each queue per pass. The daemon checks every minute.
After five failed attempts the worker logs the error and keeps the record in
`capture-spill.dead.jsonl` or `summary-hook-spill.dead.jsonl` in the data
directory. Malformed records go there immediately.

`remem status --json` reports pending extraction by task kind under
`capture_pipeline.extract_pending_by_kind`. A retry can also be ready to run.
The oldest task's creation time can predate its most recent coalesced event.

To inspect older dropped context candidates, run
`remem cleanup --dry-run --audit-retention --json`. This optional read-only
scan counts rows older than the context gate retention window (30 days by
default) and identifies references from usage, feedback or retained bundles.
It can take time on large databases. It never deletes audit records.

When inspecting `context_injection_items`, use `injection_run_id` to group
one invocation. SessionStart and UserPromptSubmit retain their existing
session and event keys. The audit breakdown in
`remem doctor --json` reads the full item history in a single pass.
Checks in the same doctor report share one set of system counters. Each
new report queries the database again.

Malformed generated extraction responses retry with the existing bounded
backoff while keeping the same source evidence. Invalid stored evidence still
requires repair; exhausted model attempts preserve raw capture and replay
ranges for inspection instead of accepting incomplete output.

Observation extraction and session rollup split large backlogs into bounded
event chunks. Each model call budgets system instructions, prompt formatting,
and evidence together; completion advances only through the processed chunk.
Raw evidence remains available when per-event prompt content is clipped. Exact
recovery retains the original range and resumes verified successful chunks
under the explicitly selected profile and one overall timeout. Already-existing
linked successors resume from their own original bounds and checkpoints; a
completed primary task does not hide a failed successor. Archived exact recovery
claims the existing family atomically, suppresses new follow-up work, and archives
unfinished members again if the attempt fails.

Workers persist fair queue and stage/project claim order, so continuing capture
in a busy project leaves room for downstream extraction and durable jobs across
once-worker restarts. A `worker --once` run admits up to four potential AI work
items and stops admitting new work after 180 seconds. It can also check up to
eight graph tasks blocked on memory extraction or human review, then continue
with other stages and jobs. Waiting tasks retain their retry allowance and
become eligible for another check after five minutes. Each Dream cluster
uses one work item. The worker saves each decision and keeps the job pending
until the remaining clusters have had their turn.

Generated memory is treated as untrusted until it passes source-support,
secret, instruction-pattern, scope, and lifecycle checks. Unsafe content is
dropped or routed to review with a diagnosable reason. Complete, user-supported
security prohibitions, research activities and explicitly analytical quotations
can enter human review in English or Chinese; they never auto-promote. Secret
values, harmful instructions and unsupported external text remain excluded.

Automatically promoted summary decisions and discoveries can enter current
context at their original summary confidence when captured local evidence,
the current summary gate, and the exact activation receipt still validate.
External content and missing or changed proof remain review-gated or excluded.
New trusted evidence can reconsider identical content that is still pending
review: remem preserves the original snapshot and links it to a fresh candidate.
Repeated evidence, human review decisions, quarantine, and suppression are
preserved. Expired operational state needs fresh evidence before renewal.

For module ownership and current data flow, read
[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

The experimental MCP `context_bundle` tool exposes the versioned, budgeted
compiler to explicit callers. The experimental `remem context-plan` command
prints a request-specific retrieval plan. These opt-in interfaces are tracked
by the [Context Bundle](docs/specs/GH932/PRODUCT.md) and
[retrieval-router](docs/specs/GH934/PRODUCT.md) contracts.

The default Codex integration stays low-noise: `SessionStart` provides stable
context, `UserPromptSubmit` provides a compact candidate index, and `Stop`
queues background summarization. Prompt candidates contain IDs, titles,
state, retrieval reason, estimated read cost, and a detail lookup hint, but no
memory bodies. They are optional leads that Codex may ignore, open, or search
beyond. The first prompt may also receive up to two continuity anchors so a
prompt such as `continue` does not depend on lexical overlap. Existing hybrid
RRF ranks memory candidates; no final confidence threshold decides relevance
for the model. Automatic extraction asks for short, specific candidate titles
without a redundant project-name prefix; existing stored titles remain intact.

For your own Codex sidebar, an optional rename convention is
`MMDD｜TYPE｜Topic`, such as `0903｜FIX｜FTS5 tokenizer mismatch`. If you use a
separate host-supported rename workflow, preview its proposed names before
applying a batch. This is host-sidebar organization only: Remem does not rename
host conversations or import those names as intent overrides. Remem's structured
session/workstream fields remain authoritative, and a host title does not change
memory types or workstream identity. See the
[session intent contract](docs/specs/session-intent-display/PRODUCT.md) and
[implementation epic #1065](https://github.com/majiayu000/remem/issues/1065).

Session/workstream label corrections use authenticated
`POST /api/v1/session-intent/preview`, then explicit confirmation through
`POST /api/v1/session-intent/apply`. Keep each sensitive option or `Bearer`
prefix and its value on the same logical line in the proposed topic and reason.
For example, `curl --oauth2-bearer\nexample-value` is rejected with HTTP 400
`session_intent_cross_line_sensitive_argument`; put the option and value on one
line before retrying. Rejection creates no preview token or audit entry and
changes no labels. Same-line sensitive values are redacted before preview.

## Everyday workflows

### Recall and inspect

```bash
remem search "database encryption"
remem search "deployment decision" --branch main --explain
remem show <memory-id>
remem why <memory-id>
remem current <state-key>
```

`remem search` keeps the terminal clean: per-query `[INFO] [search-perf]`
diagnostics are written to the log file, not stderr, in normal use. Set
`REMEM_DEBUG=1` to mirror them to stderr while debugging.

### Project aliases for Git worktrees

When a worktree has its own project key, preview an alias to the main checkout,
then apply it after checking the paths and Git proof:

```bash
remem project alias add /path/to/worktree --canonical /path/to/main \
  --actor you --reason "same project"
remem project alias add /path/to/worktree --canonical /path/to/main \
  --actor you --reason "same project" --apply
remem project alias list
remem search "decision" --project /path/to/main
remem project alias revoke /path/to/worktree \
  --actor you --reason "worktree retired" --apply
```

The main checkout must already have a project row from normal remem capture.
The alias keeps historical rows at their recorded paths while CLI and MCP
project searches include the worktree's memories. `add` and `revoke` preview
without database writes unless `--apply` is present. Revocation removes the
worktree from the main project's search scope; `list` reports active aliases
with the actor and reason from their latest activation.

Agents can use MCP `search` for compact results, then `get_observations` for
selected details. Use raw recall only when curated memory misses exact
transcript evidence:

```bash
remem raw search "exact phrase" --since 2026-06-01 --json
```

List complete host-bound sessions before reading an exact transcript:

```bash
remem raw sessions --latest 20 --json
remem raw messages --host codex-cli --source-root local \
  --project "/path/to/project" --session-id SESSION_ID --json
remem ingest-sessions --root codex-cli:archive=/path/to/sessions --json
```

Default transcript scans use `$CLAUDE_CONFIG_DIR/projects` and
`$CODEX_HOME/sessions`, falling back to `~/.claude` and `~/.codex`.
An explicitly empty override is an error. Explicit override directories must exist
and be readable; only absent inferred defaults are skipped. Explicit `--root` directories remain
supported; descendant `subagents` directories are excluded from batch scans.
Codex session modes use native source evidence: IDE is interactive, explicit
`exec` is unattended even with a Desktop originator, and subagent evidence
takes precedence. These are source labels, not proof of who initiated a run.
Existing saved modes upgrade once after checking the original classification
evidence; genuine provenance conflicts still fail the batch. This adds schema
v093: retain a database backup before upgrading; older binaries cannot open
the upgraded schema. Raw message identities and cursors are preserved.

Copy `host`, `source_root`, `project`, and `session_id` unchanged from one
`raw sessions` summary into `raw messages`. Existing scripts must add the
required `--host` selector and replace `--root LABEL=PATH` with
`--root HOST:LABEL=PATH`; the same root format applies to `raw reconcile`.
The JSON envelope reports `excluded_legacy_rows`, `excluded_legacy_sessions`,
and `excluded_legacy_identities` when some archive rows cannot enter the
host-bound session contract. Each listed session also carries additive nullable
`mmdd`, `session_intent`, `session_topic`, `display_label`, and
`session_intent_source` fields. `mmdd` is derived from the session created epoch
in the machine's local timezone; set `session_labels.timezone` in
`config.toml` or `REMEM_SESSION_LABEL_TIMEZONE` to `UTC` or a fixed offset such
as `+08:00` to pin it. The zone is read once per process, and `mmdd` is computed
at read time, so stored rows are never rewritten. The full `{MMDD}｜{INTENT}｜{topic}` label is present only when
both intent and topic are known. Stop summaries may fill those fields with
source `summary`; unknown, empty, too-long, or redacted values abstain instead
of blocking the rest of the summary. Automatic Stop rollups preserve manual
label overrides, including explicit clears, across later turns. Listing still returns healthy sessions;
`--latest N` fills that bound from healthy sessions only and does not let
unresolved rows occupy those slots. Use the skipped identities (`source_root`,
`project`, `session_id`, and `host` when known) to inspect or repair those
rows. Exact `raw messages` for a skipped selector stays fail-closed. Do not
re-ingest a skipped row unless ingest can actually claim it — many legacy
rows have no trusted host provenance.
`HOST` is `claude-code` or `codex-cli`, and `LABEL` becomes the persisted
`source_root`. Cursor snapshot evidence requires a manually configured and
verified `remem summarize --host cursor` Stop integration; filesystem `--root`
ingestion and reconciliation reject `cursor` explicitly.

### Review and govern

```bash
remem review list
remem review approve <candidate-id>
remem memory suppress memory:<id> --reason "no longer relevant"
remem govern --action stale --dry-run --json <id>
```

When the user confirms a candidate in chat, cite that message so the approval
counts as human review: `remem review approve <id> --confirmed-by-event
<event_id>` (HTTP: `confirmed_by_event`). `remem review list` prints the latest
captured user-message event id for the current Claude Code or Codex session.
Uncited and batch approvals still work but stay unattested; see
[attested human review](docs/specs/attested-human-review/PRODUCT.md).

Mutating governance commands expose previews, explicit confirmations, or
review boundaries according to their risk. Run `remem <command> --help` for
the current contract instead of relying on a copied command inventory.

MCP tools share that store with stricter wire contracts. The canonical MCP
contract is [GH981](docs/specs/GH981/PRODUCT.md), including the #1061
mutation and scope boundary:

- `save_memory`: pass `host` when the calling host is known. An omitted host is
  recorded as `unknown`, never inferred as `codex-cli`.
- `govern_memory`: dry-run first to preview IDs and current versions from that
  governance transaction. Non-dry-run mutations require `expected_versions`
  for every ID, `confirm_destructive=true`, and an explicit reason.
- `recall_user_context`: supply `project` or `cwd`. The server does not infer
  this scope from its own process working directory.

The local [Remem app](plugins/remem/apps/remem/README.md#correct-session-and-workstream-labels)
shows session/workstream labels or explicit abstention. Sessions can be filtered
by intent and created date in the browser's local timezone. Operators can correct labels in
batches with a Before/After preview, explicit confirmation, and an audit;
workstream identity and host conversation titles stay stable.

### Configure memory AI and retrieval

```bash
remem config show
remem model current
remem model use balanced --dry-run
remem embedding status
remem embedding download --model multilingual-e5-small
remem embedding backfill --limit 1000
```

`auto` embedding mode stays local unless a remem-specific API key is selected.
The verified local model is optional; the labeled feature-hash fallback remains
available. The second-stage local reranker is also optional and disabled until
configured.

Vector indexes keep each model and artifact revision in its own vector space.
Project, branch, type, and lifecycle filters apply before nearest-neighbor
selection. Automatic context uses the same vector executor as search, so old
memories remain eligible by similarity as a project grows. While a derived
index is rebuilding, an exact local scan preserves recall; large stores may
take longer until that profile's index is ready.

Use the [current configuration routes](docs/README.md#configuration), the
[local embedding contract](docs/specs/local-semantic-embedding/PRODUCT.md), and
`remem config`, `remem embedding`, or `remem reranker` help for details.

`remem usage` reports every dispatched memory-AI attempt, including failures.
Observed zero, partial, missing, invalid, and text-estimated token counts remain
distinct. Reported USD is the known priced portion; coverage counts show when
unknown rates or missing counter details make it incomplete. Failed attempts
without provider counters do not receive guessed token estimates. Historical
usage remains labeled as unverified rather than being silently reclassified.

### Share or edit memory outside the database

<!-- remem-doc-contract:current-project-export:start -->
```bash
remem sync-memory --cwd .
remem export --markdown --output ./remem-memory
remem export --pack .remem-pack
```
<!-- remem-doc-contract:current-project-export:end -->

Markdown mirrors are human-editable. Project memory packs are deterministic,
git-committable exports with provenance-aware import and quarantine behavior.
See the [memory usage guide](docs/memory-usage-guide.md) and
[project memory pack contract](docs/specs/project-memory-pack/PRODUCT.md).

## Evidence and benchmarks

The checked-in public suite separates memory-system capability evidence from
coding-agent outcome evidence. Verify it locally with:

```bash
cargo run -- bench verify --root eval/public --json-out /tmp/remem-bench-verify.json
```

Verification resolves `claims/registry.json` beside the parent of `--root`, so
an external bundle keeps `public/` and `claims/` as siblings and is independent
of the caller's working directory.

Public adversarial SQLite snapshots are capped at 64 MiB and must be canonical
`VACUUM` images; verifier-consumed artifact targets must also resolve inside the
declared public root.

The current public report does not support public benchmark claims and is
deliberately labeled
`directional_only_no_public_claim`. The historical isolated coding baseline is
useful engineering evidence, but its preloaded-memory condition is not
comparable with the current SessionStart retrieval path.

Reproduction commands, artifact schemas, claim boundaries, and current gates
live in:

- [eval/README.md](eval/README.md)
- [eval/public/README.md](eval/public/README.md)
- [eval/coding-bench/README.md](eval/coding-bench/README.md)

README claims intentionally exclude unsealed local metrics that have no
checked-in report.

## Security and privacy

- Fresh installs create a SQLCipher-encrypted database (`remem.db`) and a
  random key file (`.key`) in the same data directory (`~/.remem` or
  `REMEM_DATA_DIR`). Encryption at rest protects a copy of the database file on
  its own. It does not protect against anyone who can read the whole data
  directory or act as your user account, because the key is stored beside the
  database. `REMEM_CIPHER_KEY` can supply the key at runtime, but `remem
  install` still expects the persisted `.key` file.
- On Unix, the data directory is set to `0700` and the key file is created
  `0600`; other platforms rely on the default permissions of the user profile.
- The REST API binds to `127.0.0.1` and requires a bearer token.
- Hook-captured event previews are redacted before durable storage and before
  they are written to `remem.log`.
- The raw archive stores chat turns as they were said, inside the encrypted
  database. Raw text returned by the CLI, MCP and REST API has recognizable
  credentials replaced with `[REDACTED]`: known token formats, private keys, URL
  passwords and values assigned to credential-named keys. A password written in
  plain prose is not recognized.
- MCP and CLI workstream listings project redacted text: credential-like
  assignments, short inline secrets, and sensitive command options are replaced
  with `[REDACTED]` in returned fields (and CLI `--json` envelope `project`),
  while ordinary filesystem project paths stay readable. Stored workstream rows
  keep their canonical values for matching and scope checks, so queried output
  can differ from the database when secrets were present.
- Memory candidates and injected content pass secret and poisoning defenses.
- `remem doctor` reports encryption, plaintext residue, schema, and audit
  failures without printing memory payloads.

Read [SECURITY.md](SECURITY.md) for reporting and security policy. Operational
contracts for [SQLite tuning](docs/specs/GH949/PRODUCT.md) and
[memory-poisoning defense](docs/specs/memory-poisoning-defense/PRODUCT.md) are
kept outside the landing page.

## REST API

```bash
remem api --port 5567
TOKEN=$(cat ~/.remem/.api-token)
curl -H "Authorization: Bearer $TOKEN" http://127.0.0.1:5567/api/v1/health
curl -H "Authorization: Bearer $TOKEN" http://127.0.0.1:5567/api/v1/capabilities
```

Clients should feature-detect through `/api/v1/capabilities`. The current
endpoint and compatibility contract is maintained in
[docs/specs/SPEC-web-api.md](docs/specs/SPEC-web-api.md).

## Documentation

Use [docs/README.md](docs/README.md) as the jump page for installation,
configuration, memory lifecycle, retrieval, governance, API, plugin,
operations, architecture, and benchmark material.

The most common destinations are:

- [Architecture and data flow](docs/ARCHITECTURE.md)
- [Memory usage guide](docs/memory-usage-guide.md)
- [Memory lifecycle](docs/memory-lifecycle.md)
- [Codex plugin](plugins/remem/README.md)
- [REST API contract](docs/specs/SPEC-web-api.md)
- [Current spec index](docs/specs/README.md)
- [Changelog](CHANGELOG.md)
- [Contributing](CONTRIBUTING.md)

Running several agents at once? [Fibo](https://github.com/majiayu000/fibo) is a
separate macOS workbench that keeps their terminals running and shows which
session needs you. It does not depend on remem.

## Uninstall

Preview and remove host hooks and MCP registration without deleting memory:

```bash
remem uninstall --dry-run
remem uninstall
```

The encrypted database remains in the configured `REMEM_DATA_DIR`. Back it up
before manually deleting that directory if data removal is intended. Ordinary
file deletion removes remem's local data but does not guarantee secure erasure
from filesystem snapshots, backups, or the underlying storage media.

## License

MIT
