#!/usr/bin/env python3
"""Guard release workflow safety and auto-release tag-state behavior."""

from __future__ import annotations

import contextlib
from http.client import HTTPResponse
import io
import json
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path
from unittest.mock import Mock, patch
from urllib.error import HTTPError, URLError

import check_release_registry
import surface_lifecycle_release
from generate_plugin_release_manifest import parse_checksums


ROOT = Path(__file__).resolve().parents[2]
AUTO_RELEASE = ROOT / ".github/workflows/auto-release.yml"
RELEASE = ROOT / ".github/workflows/release.yml"
TAG_STATE_SCRIPT = ROOT / "scripts/ci/auto_release_check_tag_state.sh"


def die(message: str) -> None:
    print(f"FAIL: {message}", file=sys.stderr)
    sys.exit(1)


def run(cmd: list[str], cwd: Path, env: dict[str, str] | None = None) -> subprocess.CompletedProcess[str]:
    merged_env = os.environ.copy()
    if env:
        merged_env.update(env)
    return subprocess.run(
        cmd,
        cwd=cwd,
        env=merged_env,
        text=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        check=False,
    )


def require_ok(cmd: list[str], cwd: Path, env: dict[str, str] | None = None) -> subprocess.CompletedProcess[str]:
    result = run(cmd, cwd, env)
    if result.returncode != 0:
        die(
            f"{' '.join(cmd)} failed in {cwd}\nstdout:\n{result.stdout}\nstderr:\n{result.stderr}"
        )
    return result


def check_workflow_text() -> None:
    text = AUTO_RELEASE.read_text(encoding="utf-8")
    required = [
        "github.event.workflow_run.event == 'push'",
        "CI_EVENT: ${{ github.event.workflow_run.event }}",
        "CI_HEAD_BRANCH: ${{ github.event.workflow_run.head_branch }}",
        "CI_HEAD_SHA: ${{ github.event.workflow_run.head_sha }}",
        'if [ "$CI_EVENT" != "push" ]; then',
        'if [ "$CI_HEAD_BRANCH" != "main" ]; then',
        'if [ "$CI_HEAD_SHA" != "$(git rev-parse HEAD)" ]; then',
        "run: bash scripts/ci/auto_release_check_tag_state.sh",
        "TAG_EXISTS: ${{ steps.tag.outputs.exists }}",
        "TAG_SHA: ${{ steps.tag.outputs.tag_sha }}",
        'if [ "$TAG_EXISTS" = "true" ] && [ "$TAG_SHA" != "$(git rev-parse HEAD)" ]; then',
        "refusing to dispatch release workflow for an unverified tag",
    ]
    for needle in required:
        if needle not in text:
            die(f"auto-release workflow is missing {needle!r}")

    forbidden = [
        '[ "${{ github.event.workflow_run.head_branch }}"',
        '[ "${{ github.event.workflow_run.head_sha }}"',
    ]
    for needle in forbidden:
        if needle in text:
            die(f"auto-release workflow embeds unsafe shell context {needle!r}")

    release_text = RELEASE.read_text(encoding="utf-8")
    for needle in [
        "fetch-depth: 2",
        "python3 scripts/ci/check_public_surface.py",
        'python3 scripts/ci/check_surface_baseline.py "${GITHUB_SHA}^"',
        "GH_TOKEN: ${{ github.token }}",
        "cp docs/specs/GH969/surface-manifest.json artifacts/surface-manifest.json",
        "artifacts/surface-manifest.json",
    ]:
        if needle not in release_text:
            die(f"release workflow is missing lifecycle asset step {needle!r}")



def check_manifest_artifact_identity() -> None:
    # The release job recursively collects archives but release assets use basenames.
    names = ("darwin-arm64", "darwin-x64", "linux-arm64", "linux-x64")
    files = [f"remem-{name}.tar.gz" for name in names]
    rows = [f"{i:064x}  ./build/{filename}" for i, filename in enumerate(files, 1)]
    source = Mock(spec=Path)
    source.read_text.return_value = "\n".join(rows)
    expected = {name: {"file": filename, "sha256": f"{i:064x}"}
                for i, (name, filename) in enumerate(zip(names, files), 1)}
    if parse_checksums(source) != expected:
        die("a unique archive for each platform must retain its own checksum")

    other = f"{99:064x}  ./other/{files[-1]}"
    for ambiguous in (rows + [other], [other] + rows, rows + [rows[-1]]):
        source.read_text.return_value = "\n".join(ambiguous)
        try:
            parse_checksums(source)
        except ValueError as exc:
            if f"duplicate runtime artifact in SHA256SUMS: {files[-1]}" != str(exc):
                raise
        else:
            die("duplicate release assets must not silently select the last checksum")


def check_distribution_channels() -> None:
    text = RELEASE.read_text(encoding="utf-8")
    for job, dependency in (
        ("publish-npm", "release"),
        ("publish-dsh", "release"),
        ("publish-mcp-registry", "publish-npm"),
    ):
        if f"\n  {job}:\n    needs: {dependency}\n" not in text:
            die(f"{job} must depend on {dependency} only")

    for workflow in (AUTO_RELEASE, RELEASE):
        source = workflow.read_text(encoding="utf-8")
        if "NPM_TOKEN" in source or "NODE_AUTH_TOKEN" in source:
            die(f"{workflow.name} must not require an npm publish token")

    for job in ("publish-npm", "publish-dsh"):
        config = text.split(f"\n  {job}:\n", 1)[1].split("\n    steps:", 1)[0]
        permissions = config.partition("\n    permissions:\n")[2].split("\n    env:", 1)[0]
        if "      id-token: write" not in permissions.splitlines():
            die(f"{job} must grant job-scoped OIDC for npm trusted publishing")

    wrapper = {"name": "@remem-ai/remem", "version": "1.2.3"}
    with patch.object(check_release_registry, "urlopen", return_value=io.StringIO(json.dumps(wrapper))) as fetch:
        if not check_release_registry.published("npm", wrapper):
            die("an existing npm version must skip publication on retry")
        if not fetch.call_args.args[0].full_url.endswith("/%40remem-ai%2Fremem/1.2.3"):
            die("npm must be queried for the exact scoped package version")

    for status in (404, 503):
        error = HTTPError("https://registry.npmjs.org", status, "fixture", None, None)
        with patch.object(check_release_registry, "urlopen", side_effect=error):
            try:
                exists = check_release_registry.published("npm", wrapper)
            except HTTPError:
                if status == 404:
                    die("a missing package version must allow publication")
            else:
                if exists or status != 404:
                    die("only a missing package version may allow publication")

    manifest = {
        "name": "io.github.majiayu000/remem",
        "version": "1.2.3",
        "packages": [{"registryType": "npm", "identifier": wrapper["name"], "version": wrapper["version"]}],
    }
    with patch.object(check_release_registry, "urlopen", return_value=io.StringIO(json.dumps({"server": manifest}))):
        if not check_release_registry.published("mcp", manifest):
            die("an existing MCP Registry version must skip publication on retry")

    wrong_version = {"server": {**manifest, "packages": [{**manifest["packages"][0], "version": "1.2.2"}]}}
    with patch.object(check_release_registry, "urlopen", return_value=io.StringIO(json.dumps(wrong_version))):
        try:
            check_release_registry.published("mcp", manifest)
        except ValueError:
            pass
        else:
            die("a different npm version cannot satisfy the MCP Registry check")


def run_registry_check(channel: str, manifest: dict, responses: list, wait: bool) -> tuple[int, str, str, int, float]:
    """Run the registry CLI on a fake clock; the last response repeats forever."""
    clock = 0.0
    calls = 0

    def fake_sleep(seconds: float) -> None:
        nonlocal clock
        clock += seconds

    def fake_urlopen(request, timeout):
        nonlocal calls
        response = responses[min(calls, len(responses) - 1)]
        calls += 1
        if response == "short HTTP body":
            sock = Mock()
            sock.makefile.return_value = io.BytesIO(b"HTTP/1.1 200 OK\r\nContent-Length: 20\r\n\r\n{")
            body = HTTPResponse(sock)
            body.begin()
            return body
        if isinstance(response, int):
            raise HTTPError(request.full_url, response, "fixture", None, None)
        if isinstance(response, Exception):
            raise response
        return io.StringIO(json.dumps(response))

    stdout, stderr = io.StringIO(), io.StringIO()
    with tempfile.TemporaryDirectory() as raw_tmp:
        path = Path(raw_tmp) / "manifest.json"
        path.write_text(json.dumps(manifest), encoding="utf-8")
        argv = ["check_release_registry.py", channel, str(path)] + (["--wait"] if wait else [])
        with (
            patch.object(sys, "argv", argv),
            patch.object(check_release_registry, "urlopen", side_effect=fake_urlopen),
            patch.object(check_release_registry.time, "sleep", side_effect=fake_sleep),
            patch.object(check_release_registry.time, "monotonic", side_effect=lambda: clock),
            contextlib.redirect_stdout(stdout),
            contextlib.redirect_stderr(stderr),
        ):
            code = check_release_registry.main()
    return code, stdout.getvalue().strip(), stderr.getvalue(), calls, clock


def check_registry_wait() -> None:
    npm = {"name": "@remem-ai/remem", "version": "1.2.3"}
    server = {
        "name": "io.github.majiayu000/remem",
        "version": "1.2.3",
        "packages": [{"registryType": "npm", "identifier": npm["name"], "version": npm["version"]}],
    }
    wrong_server = {**server, "packages": [{**server["packages"][0], "version": "1.2.2"}]}
    limit = check_release_registry.WAIT_TIMEOUT_SECONDS
    for channel, manifest, record, wrong in (
        ("npm", npm, npm, {**npm, "version": "1.2.2"}),
        ("mcp", server, {"server": server}, {"server": wrong_server}),
    ):
        # (case, wait, responses, exit code, stdout, request count, elapsed seconds); None skips a check.
        cases = [
            ("no wait, published", False, [record], 0, "true", 1, 0),
            ("no wait, missing", False, [404, record], 0, "false", 1, 0),
            ("no wait, server error", False, [503, record], 1, "", 1, 0),
            ("no wait, short HTTP body", False, ["short HTTP body", record], 1, "", 1, 0),
            ("no wait, mismatch", False, [wrong, record], 1, "", 1, 0),
            ("already published", True, [record], 0, "true", 1, 0),
            ("75s propagation delay", True, [404] * 15 + [record], 0, "true", 16, 75),
            ("transient errors", True, [503, 429, URLError("reset"), TimeoutError("slow"), record], 0, "true", 5, 20),
            ("short HTTP body then complete", True, ["short HTTP body", record], 0, "true", 2, 5),
            ("always short HTTP body", True, ["short HTTP body"], 1, "", None, limit),
            ("mismatch", True, [wrong, record], 1, "", 1, 0),
            ("mismatch after 404", True, [404, wrong, record], 1, "", 2, 5),
            ("forbidden", True, [403, record], 1, "", 1, 0),
            ("never published", True, [404], 1, "", None, limit),
            ("registry down", True, [503], 1, "", None, limit),
        ]
        for case, wait, responses, *expected in cases:
            code, stdout, stderr, calls, elapsed = run_registry_check(channel, manifest, responses, wait)
            actual = [code, stdout, calls if expected[2] is not None else None, elapsed]
            if actual != expected:
                die(f"registry check {channel}/{case}: expected {expected}, got {actual}\nstderr:\n{stderr}")
            if elapsed == limit and f"unavailable on {channel} after {limit}s" not in stderr:
                die(f"registry check {channel}/{case} must report the timeout, got:\n{stderr}")

    text = RELEASE.read_text(encoding="utf-8")
    for command in (
        "npm npm/remem/package.json --wait",
        "npm plugins/dsh-remem/package.json --wait",
        "mcp server.json --wait",
    ):
        if f"check_release_registry.py {command}\n" not in text:
            die(f"release workflow must confirm publication with {command!r}")


def git_init(path: Path) -> None:
    require_ok(["git", "init", "-b", "main"], path)
    require_ok(["git", "config", "user.email", "ci@example.invalid"], path)
    require_ok(["git", "config", "user.name", "CI Test"], path)


def commit_file(repo: Path, name: str, text: str) -> None:
    (repo / name).write_text(text, encoding="utf-8")
    require_ok(["git", "add", name], repo)
    require_ok(["git", "commit", "-m", f"commit {name}"], repo)


def make_repo_with_origin(tmp: Path) -> Path:
    remote = tmp / "remote.git"
    repo = tmp / "repo"
    require_ok(["git", "init", "--bare", str(remote)], tmp)
    repo.mkdir()
    git_init(repo)
    require_ok(["git", "remote", "add", "origin", str(remote)], repo)
    return repo


def run_tag_state(repo: Path, tag: str, version: str) -> subprocess.CompletedProcess[str]:
    output = repo / "github-output.txt"
    output.write_text("", encoding="utf-8")
    return run(
        ["bash", str(TAG_STATE_SCRIPT)],
        repo,
        {
            "TAG": tag,
            "VERSION": version,
            "GITHUB_OUTPUT": str(output),
        },
    )


def check_tag_state_script() -> None:
    if not TAG_STATE_SCRIPT.exists():
        die("missing scripts/ci/auto_release_check_tag_state.sh")

    with tempfile.TemporaryDirectory() as raw_tmp:
        tmp = Path(raw_tmp)
        repo = make_repo_with_origin(tmp)
        commit_file(repo, "a.txt", "first\n")
        require_ok(["git", "tag", "-a", "v1.2.3", "-m", "Release v1.2.3"], repo)
        require_ok(["git", "push", "origin", "main", "--tags"], repo)
        first_sha = require_ok(["git", "rev-list", "-n", "1", "v1.2.3"], repo).stdout.strip()

        commit_file(repo, "b.txt", "second\n")
        result = run_tag_state(repo, "v1.2.3", "1.2.3")
        if result.returncode != 0:
            die(f"existing released tag should be a no-op\nstderr:\n{result.stderr}")
        output = (repo / "github-output.txt").read_text(encoding="utf-8")
        if "exists=true" not in output or f"tag_sha={first_sha}" not in output:
            die(f"existing tag output was wrong:\n{output}")

    with tempfile.TemporaryDirectory() as raw_tmp:
        tmp = Path(raw_tmp)
        repo = make_repo_with_origin(tmp)
        commit_file(repo, "a.txt", "first\n")
        require_ok(["git", "tag", "-a", "v1.2.2", "-m", "Release v1.2.2"], repo)
        require_ok(["git", "push", "origin", "main", "--tags"], repo)
        result = run_tag_state(repo, "v1.2.3", "1.2.3")
        if result.returncode != 0:
            die(f"newer staged version should be taggable\nstderr:\n{result.stderr}")
        output = (repo / "github-output.txt").read_text(encoding="utf-8")
        if "exists=false" not in output:
            die(f"new tag output was wrong:\n{output}")

    with tempfile.TemporaryDirectory() as raw_tmp:
        tmp = Path(raw_tmp)
        repo = make_repo_with_origin(tmp)
        commit_file(repo, "a.txt", "first\n")
        require_ok(["git", "tag", "-a", "v1.2.3", "-m", "Release v1.2.3"], repo)
        require_ok(["git", "push", "origin", "main", "--tags"], repo)
        result = run_tag_state(repo, "v1.2.2", "1.2.2")
        if result.returncode == 0:
            die("older staged version without its tag should fail")


def check_surface_release_verifier() -> None:
    kinds = {"rust_export", "mcp_tool"}
    manifest = {
        "schema_version": 2,
        "records": [
            {"surface_kind": kind, "public_entry_points": [f"fixture-{kind}"]}
            for kind in kinds
        ],
    }
    assets = [{"name": name} for name in surface_lifecycle_release.REQUIRED_ASSETS]
    metadata = {"tagName": "v1.2.3", "isDraft": False, "assets": assets}
    original = surface_lifecycle_release._gh

    def fake_gh(arguments: list[str]) -> str:
        if arguments[1] == "view":
            return json.dumps(metadata)
        directory = Path(arguments[arguments.index("--dir") + 1])
        (directory / "surface-manifest.json").write_text(json.dumps(manifest), encoding="utf-8")
        return ""

    surface_lifecycle_release._gh = fake_gh
    try:
        baseline = surface_lifecycle_release.verified_release_baseline("v1.2.3", kinds)
    finally:
        surface_lifecycle_release._gh = original
    expected = {kind: {f"fixture-{kind}"} for kind in kinds}
    if baseline != expected:
        die(f"release surface baseline was wrong: {baseline!r}")
    metadata["isDraft"] = True
    surface_lifecycle_release._gh = fake_gh
    try:
        try:
            surface_lifecycle_release.verified_release_baseline("v1.2.3", kinds)
            die("draft release advanced the published surface baseline")
        except RuntimeError as exc:
            if "non-draft" not in str(exc):
                raise
    finally:
        surface_lifecycle_release._gh = original


def main() -> int:
    if shutil.which("git") is None:
        die("git is required")
    check_workflow_text()
    check_manifest_artifact_identity()
    check_distribution_channels()
    check_registry_wait()
    check_tag_state_script()
    check_surface_release_verifier()
    print("release workflow check: ok")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
