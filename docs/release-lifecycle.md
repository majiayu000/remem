# remem Release Lifecycle

This checklist keeps remem's source version, binary assets, package registries,
plugin runtime metadata, and install paths aligned.

## Before Auto Tagging

- [ ] `Cargo.toml`, `Cargo.lock`, `plugins/remem/.codex-plugin/plugin.json`,
      `plugins/remem/runtimes/remem-releases.json`, and
      `npm/remem/package.json` use the same source version.
- [ ] `CHANGELOG.md` has an `Unreleased` section that mentions the current
      source version, or a top section for the release version being tagged.
- [ ] If the version is not published yet,
      `plugins/remem/runtimes/remem-releases.json` uses
      `state: "unreleased"`, has `assets: {}`, and does not set `base_url`.
- [ ] README install commands and distribution badges still point to live
      channels: Homebrew, GitHub Releases, crates.io, npm, and source build.
- [ ] Public surface checks pass:

```bash
python3 scripts/ci/check_plugin_version_sync.py
python3 scripts/ci/check_public_surface.py
python3 scripts/ci/check_public_claims.py
python3 scripts/ci/check_file_size.py
python3 scripts/ci/check_migration_concerns.py
python3 scripts/ci/check_release_workflows.py
```

## Automatic Tagging

When enabled, `Auto Release` creates release tags after `CI`
passes on `main`. Before tagging, `.github/workflows/auto-release.yml` verifies that:

- required release secrets are present (`CRATES_IO_TOKEN` and `HOMEBREW_TAP_TOKEN`)
- the completed `CI` run was a trusted `push` event on `main`
- the checked-out commit is the exact `main` push commit that passed CI
- release metadata is synchronized with `Cargo.toml`
- `plugins/remem/runtimes/remem-releases.json` marks the current version as
  `state: "unreleased"` with empty `assets`
- an existing matching `vX.Y.Z` tag is treated as immutable instead of being
  moved
- when creating a new tag, the source version is newer than the latest existing
  semver release tag

When all gates pass, the workflow creates the annotated `vX.Y.Z` tag and then
dispatches `.github/workflows/release.yml` against that tag ref. The explicit
dispatch is required because GitHub suppresses downstream workflow triggers
from tags created with the default `GITHUB_TOKEN`.

If the matching tag already exists, Auto Release does not move it. If the
GitHub Release for that tag already exists, the dispatch step is a no-op; if the
tag exists but the Release is missing, Auto Release dispatches `release.yml`
against the existing tag ref only when the tag points at the same commit that
passed the trusted `main` CI run. A stale or manually-created tag pointing at a
different commit fails before dispatch.

The release workflow builds assets, creates the GitHub Release, publishes
crates.io, and publishes npm. It also accepts manual `workflow_dispatch`, but
only when the selected ref is a `v*` tag.

Manual tag pushes remain a break-glass fallback only. Prefer rerunning
`Auto Release` with `workflow_dispatch` after fixing the failed gate.

## npm trusted publishing

The wrapper (`@remem-ai/remem`) and DSH adapter (`@remem-ai/dsh-remem`)
are separate npm packages. For each package, an npm maintainer must configure
its own [trusted publisher](https://docs.npmjs.com/trusted-publishers/) shortly
before that package's next planned release:

- Provider: GitHub Actions; owner: `majiayu000`; repository: `remem`;
  workflow filename: `release.yml` (not `auto-release.yml`). Leave the
  environment name empty: neither publish job declares one.
- Explicitly allow direct `npm publish`. Stage-only permission does not cover
  this workflow, and separate dist-tag management permission is not needed.
- Complete the first successful publish for that binding within two days
  of creating it. If it expires, recreate it for the next real release;
  don't bump a package just to validate its binding.

Both jobs use GitHub-hosted runners and OIDC instead of a stored npm token.
After each package actually publishes, check its non-skipped publish step,
read back its exact version on npm, and verify that the npm provenance points
to this repository, tagged commit and release workflow. For example:

```bash
npm view '@remem-ai/remem@X.Y.Z' version dist.attestations --json
npm view '@remem-ai/dsh-remem@A.B.C' version dist.attestations --json
```

A skipped publish only proves the version already exists. In particular,
a successful wrapper release does not validate an unchanged adapter's binding.

## Public Claim Policy

README, changelog, release notes, and release-adjacent docs must link public
benchmark claims to committed report artifacts and the claim level they satisfy.
Until the linked artifacts pass the relevant gate, use directional wording only.

Allowed claim levels:

| Level | Claim | Required evidence |
|---|---|---|
| 1 | Reproducible local memory benchmark | A memory-system report from a clean checkout, full reproduction commands, and a passing artifact verifier. |
| 2 | Coding-agent outcome improvement | A passing artifact verifier; the #931 `no_memory` / `remem_e2e` / `curated_file_budgeted` matrix on the registered 16-task set, exactly registered run indices 0/1/2 per task and condition; positive remem delta versus `no_memory`; reported token/turn/wall-time regressions; and the coding outcome stop-loss gate. |
| 3 | Public SOTA claim | A public benchmark comparison using the same model, budget, harness, and published artifacts; wording must name the benchmark and condition instead of generalizing to all long-term memory or all coding agents. |

The coding outcome stop-loss gate applies to README, release, marketing, and
roadmap wording that says remem improves coding-agent outcomes, beats a
maintained context file, or is broadly superior for coding workflows. The gate
passes only when all of these are true:

- `remem_e2e` beats `no_memory` on resolved rate by at least 10 percentage
  points and its paired 95% bootstrap interval has a lower bound above 0.
- `remem_e2e` versus `curated_file_budgeted` has a paired 95% interval lower
  bound of at least -3 percentage points and reduces human maintenance time by
  at least 70% on the same denominator.
- token and latency costs are reported as mandatory secondary outcomes.
- `memory_hurt` stays at or below 2% and `stale_memory_followed` stays at or
  below 1% across the 48 registered `remem_e2e` tuples; missing or ambiguous
  causal evidence makes the gate insufficient rather than counting as no harm.
- privacy and non-retention leak rate is 0 on the adversarial suite.
- All linked artifacts reproduce from a clean checkout.

If `curated_file_budgeted` ties or beats remem with lower cost and no material usability
downside, record the stop-loss signal in the M6 roadmap before strengthening
release wording. The next slice should focus on ergonomics, export/import,
human-maintained memory workflows, and context-file integration.

Current public baseline: `eval/public/reports/baseline.md` and
`eval/public/reports/baseline.json` are `directional_only_no_public_claim`. They
do not support SOTA, broad superiority, or coding-task superiority wording.
CI enforces this boundary with:

```bash
python3 scripts/ci/check_public_claims.py
```

## Local Verification

Run focused checks before release approval:

```bash
sh -n install.sh
node --test plugins/remem/scripts/remem-runtime.test.js npm/remem/scripts/install.test.js
cargo fmt --check
cargo check --locked
```

Run the full suite before submission or release approval:

```bash
cargo test
```

Package dry runs:

```bash
cargo publish --dry-run --locked
npm pack ./npm/remem --pack-destination "$(mktemp -d)"
```

## Release Workflow Contract

The GitHub release workflow must produce:

- `remem-darwin-arm64.tar.gz`
- `remem-darwin-x64.tar.gz`
- `remem-linux-arm64.tar.gz`
- `remem-linux-x64.tar.gz`
- `SHA256SUMS`
- release-hosted `remem-releases.json` with exact sha256 values for all four
  platform archives

The npm wrapper downloads from the release-hosted manifest for its exact package
version. Do not publish npm until the GitHub Release assets are available.

## Post-Release Verification

After the tag workflow finishes:

```bash
curl -fsSI https://github.com/majiayu000/remem/releases/download/vX.Y.Z/remem-releases.json
npm view @remem-ai/remem@X.Y.Z version
cargo search remem-ai --limit 1
curl -fsS "https://registry.modelcontextprotocol.io/v0.1/servers/io.github.majiayu000%2Fremem/versions/X.Y.Z"
```

Clean install smoke:

```bash
install_dir="$(mktemp -d)"
REMEM_VERSION=vX.Y.Z REMEM_NO_CONFIG=1 REMEM_INSTALL_DIR="$install_dir" sh ./install.sh
"$install_dir/remem" --version
```

On macOS ARM, also verify ad-hoc signing after install:

```bash
codesign -dv "$install_dir/remem"
```

Then run:

```bash
remem install --target codex
remem doctor
remem search "last decision"
```

Do not announce a release until the GitHub Release, crates.io package, npm
package, MCP registry entry, and clean install smoke all agree on the same
version.

Once they agree, finalize `CHANGELOG.md` on `main`:

- [ ] Replace `Unreleased` in the released version's heading with the GitHub
      Release date in UTC, for example `## [X.Y.Z] - 2026-12-03`.
- [ ] Mark every staged version between the previous release and this one as
      `Not published (shipped in X.Y.Z)`. `check_version_bump.py` requires a
      version bump on every binary-impacting pull request, so most staged
      versions are never tagged; their changes ship in the next release.
- [ ] Leave `plugins/remem/runtimes/remem-releases.json` in its staged
      `state: "unreleased"` form. When Auto Release is enabled, it fails on
      every `main` push while the current version is not staged that way.

The MCP registry entry is published by the `publish-mcp-registry` release job
from the repo-root `server.json` via GitHub OIDC (no long-lived token). The
registry validates ownership through the `mcpName` field inside the published
npm package, so the registry publish runs after `publish-npm` confirms the exact
version on npm. The optional DSH adapter has an independent `publish-dsh` job.

If a distribution job fails, rerun that job from the same tag's workflow run.
A rerun uses the workflow version recorded in that run.
Each npm and MCP job checks the exact version before writing. An existing
version skips the publish step and is read back. Read errors other than HTTP
404 fail the job. A DSH failure can be retried independently of the primary
npm wrapper and MCP Registry entry.
