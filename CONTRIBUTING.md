# Contributing to remem

Thanks for your interest in contributing!

## Development Setup

```bash
git clone https://github.com/majiayu000/remem.git
cd remem
python3 -m pip install --requirement scripts/ci/requirements.txt
cargo install cargo-nextest --locked
cargo build
```

## Local Checks

For code changes, run only the tests your change can affect while iterating, then
run the full suite once on the final commit before submission:

```bash
cargo fmt --check
cargo check
cargo nextest run --no-default-features --features local-onnx <filter>   # while iterating
cargo nextest run --no-default-features --features local-onnx --no-fail-fast --test-threads 4   # once, before the PR
```

The full preflight already includes that last command. See
[AGENTS.md](AGENTS.md#commands) for when a full run does not need repeating.
Without `cargo-nextest`, `cargo test` runs the same tests, only much slower.

Use this ladder to choose the smallest useful checks for the change:

| Change type | Focused checks |
| --- | --- |
| Docs only | Run `python3 scripts/ci/test_check_documentation_contracts.py` and `python3 scripts/ci/check_documentation_contracts.py`, then `git diff --check`; review rendered Markdown when formatting matters. |
| CLI behavior | Run the targeted CLI parser/action test, then `cargo nextest run <changed_surface>` for the affected command. |
| MCP transport, tool schemas, or response contracts | Run `cargo nextest run --locked --no-default-features --lib mcp::server`. If the change also affects local semantic retrieval, run the relevant tests with `--features local-onnx` as well. |
| Plugin or npm wrapper | Run `node --test plugins/remem/scripts/remem-runtime.test.js plugins/remem/apps/remem/request-security.test.js plugins/remem/apps/remem/server.test.js npm/remem/scripts/install.test.js`; include `python3 scripts/ci/check_plugin_version_sync.py` when versions, runtime assets, or plugin metadata change. |
| API behavior | Run the focused API test such as `cargo nextest run api` or `cargo nextest run --test api_public`, then check the relevant API docs/spec note. |
| Eval changes | Run the focused eval command or test for the changed fixture/gate, then `cargo run -- eval-gates --json-out /tmp/remem-eval-gates.json` when thresholds or committed baselines are touched. |

Behavior changes need targeted regression tests that prove the new behavior
and the old failure mode before relying on the full suite.

Pull request CI also runs plugin/runtime and release-safety checks:

```bash
python3 scripts/ci/check_plugin_version_sync.py
node --test plugins/remem/scripts/remem-runtime.test.js plugins/remem/apps/remem/server.test.js npm/remem/scripts/install.test.js
python3 scripts/ci/check_version_bump.py <base-sha> HEAD
cargo clippy -- -D warnings
cargo run -- eval-extraction --json --check-baseline
cargo run -- eval-gates --json-out /tmp/remem-eval-gates.json
```

Use repo-local skills under `.agents/skills/` for fragile maintenance flows
such as plugin version synchronization and first-run smoke validation.

### Local preflight resource cap

The full local PR preflight runs four Rust tests at once by default, which keeps
local verification from consuming every CPU core. To choose a different positive
number, pass `--cargo-test-threads N` to `scripts/ci/check_pr_preflight.py`. It
uses `cargo nextest`, and falls back to `cargo test` with a notice when nextest is
not installed. All of this applies only to the local preflight; CI's direct
`cargo test` command is unchanged. `--fast` omits the Rust suite.

## Guidelines

- Follow existing code style
- Add tests for new features
- Commit messages: `<type>: <description>` (feat/fix/refactor/docs/test/chore)

## Pull Requests

1. Fork the repo and create your branch from `main`
2. Ensure tests pass
3. Submit a PR with a clear description

### Review

Every pull request must still pass the applicable ordinary CI checks and receive
normal maintainer review. Changes involving authentication, secrets, security
boundaries, or private vulnerability information require explicit human
security review.
