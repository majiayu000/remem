#!/usr/bin/env python3
"""Run PR CI gates locally without short-circuiting on the first failure."""

from __future__ import annotations

import argparse
import os
import platform
import shutil
import subprocess
import sys
import tempfile
from dataclasses import dataclass
from pathlib import Path

from run_sessionstart_context_gate_smoke import (
    CARGO_COMMAND, parse_remem_executable, print_cargo_diagnostics,
)


ROOT = Path(__file__).resolve().parents[2]
DEFAULT_CARGO_TEST_THREADS = 4
SESSIONSTART_SMOKE_COMMAND = [
    "python3",
    "scripts/ci/run_sessionstart_context_gate_smoke.py",
]
SESSIONSTART_RUNNER_TEST_COMMAND = [
    "python3",
    "scripts/ci/test_run_sessionstart_context_gate_smoke.py",
]


@dataclass
class StepResult:
    name: str
    status: str
    detail: str = ""


def run(
    name: str,
    command: list[str],
    *,
    env: dict[str, str] | None = None,
    cwd: Path = ROOT,
) -> StepResult:
    print(f"\n==> {name}", flush=True)
    print("+ " + " ".join(command), flush=True)
    merged_env = os.environ.copy()
    if env:
        merged_env.update(env)
    try:
        result = subprocess.run(command, cwd=cwd, env=merged_env, check=False)
    except OSError as exc:
        return StepResult(name, "FAIL", f"cannot run {command[0]}: {exc}")
    if result.returncode == 0:
        return StepResult(name, "PASS")
    return StepResult(name, "FAIL", f"exit {result.returncode}")


def run_dsh_lifecycle() -> StepResult:
    """Install the pinned adapter and test it against this checkout's Cargo artifact."""
    install = run("Install DSH lifecycle dependencies", ["npm", "ci", "--prefix", "plugins/dsh-remem"])
    if install.status != "PASS":
        return install
    print("\n==> Build remem for the DSH lifecycle suite", flush=True)
    try:
        build = subprocess.run(CARGO_COMMAND, cwd=ROOT, text=True, capture_output=True, check=False)
    except OSError as exc:
        return StepResult("Test DSH lifecycle", "FAIL", f"cannot run {CARGO_COMMAND[0]}: {exc}")
    if build.stderr:
        sys.stderr.write(build.stderr)
    print_cargo_diagnostics(build.stdout)
    if build.returncode != 0:
        return StepResult("Test DSH lifecycle", "FAIL", f"Cargo build exit {build.returncode}")
    executable = parse_remem_executable(build.stdout)
    if executable is None:
        return StepResult("Test DSH lifecycle", "FAIL", "Cargo did not report a remem executable")
    return run("Test DSH lifecycle", ["npm", "test", "--prefix", "plugins/dsh-remem"],
               env={"REMEM_DSH_BINARY": str(executable)})


def run_expected_failure(
    name: str,
    command: list[str],
    expected_text: str,
    log_path: Path,
    *,
    cwd: Path = ROOT,
) -> StepResult:
    print(f"\n==> {name}", flush=True)
    print("+ " + " ".join(command), flush=True)
    with log_path.open("w", encoding="utf-8") as handle:
        try:
            result = subprocess.run(
                command,
                cwd=cwd,
                stdout=handle,
                stderr=subprocess.STDOUT,
                text=True,
                check=False,
            )
        except OSError as exc:
            return StepResult(name, "FAIL", f"cannot run {command[0]}: {exc}")
    text = log_path.read_text(encoding="utf-8", errors="replace")
    print(text)
    if result.returncode == 0:
        return StepResult(name, "FAIL", "expected non-zero exit")
    if expected_text not in text:
        return StepResult(name, "FAIL", f"missing expected output: {expected_text}")
    return StepResult(name, "PASS")


def read_pr_body(args: argparse.Namespace) -> tuple[str | None, str | None]:
    if args.pr_body_file:
        try:
            return Path(args.pr_body_file).read_text(encoding="utf-8"), None
        except OSError as exc:
            return None, f"cannot read PR body file {args.pr_body_file}: {exc}"
    body = os.environ.get("GITHUB_PR_BODY")
    if body:
        return body, None
    if args.skip_pr_body_checks:
        return None, None
    return None, "missing PR body; pass --pr-body-file or set GITHUB_PR_BODY"


def add_pr_body_steps(
    results: list[StepResult],
    args: argparse.Namespace,
    base: str,
    head: str,
) -> None:
    body, error = read_pr_body(args)
    if error:
        results.append(StepResult("Check spec lifecycle", "FAIL", error))
        return
    if body is None:
        results.append(StepResult("Check spec lifecycle", "SKIP", "--skip-pr-body-checks"))
        return
    env = {
        "GITHUB_PR_BODY": body,
        "GITHUB_PR_TITLE": args.pr_title or os.environ.get("GITHUB_PR_TITLE", ""),
    }
    results.append(
        run(
            "Check spec lifecycle",
            ["python3", "scripts/ci/check_spec_lifecycle.py", base, head],
            env=env,
        )
    )


def fast_steps(base: str, head: str) -> list[tuple[str, list[str]]]:
    return [
        ("Check plugin version sync", ["python3", "scripts/ci/check_plugin_version_sync.py"]),
        (
            "Test documentation contracts",
            ["python3", "scripts/ci/test_check_documentation_contracts.py"],
        ),
        (
            "Check documentation contracts",
            ["python3", "scripts/ci/check_documentation_contracts.py"],
        ),
        (
            "Test SessionStart artifact runner",
            SESSIONSTART_RUNNER_TEST_COMMAND,
        ),
        (
            "Build current remem and prove isolated SessionStart smoke",
            SESSIONSTART_SMOKE_COMMAND,
        ),
        ("Check public surface", ["python3", "scripts/ci/check_public_surface.py"]),
        ("Check published surface baseline", ["python3", "scripts/ci/check_surface_baseline.py", base]),
        (
            "Self-test surface lifecycle guard",
            ["python3", "scripts/ci/check_public_surface.py", "--self-test"],
        ),
        ("Self-test REST surface fingerprints", ["python3", "scripts/ci/surface_lifecycle_rest.py"]),
        ("Check public benchmark claims", ["python3", "scripts/ci/check_public_claims.py"]),
        ("Check source file size guard", ["python3", "scripts/ci/check_file_size.py"]),
        (
            "Check active-memory write boundary",
            ["python3", "scripts/ci/check_active_memory_writes.py"],
        ),
        (
            "Self-test active-memory write boundary",
            ["python3", "scripts/ci/check_active_memory_writes.py", "--self-test"],
        ),
        (
            "Check module dependency direction",
            ["python3", "scripts/ci/check_module_dependencies.py", "--base", base],
        ),
        (
            "Self-test module dependency direction",
            ["python3", "scripts/ci/check_module_dependencies.py", "--self-test"],
        ),
        (
            "Check migration concerns",
            ["python3", "scripts/ci/check_migration_concerns.py"],
        ),
        ("Check release workflows", ["python3", "scripts/ci/check_release_workflows.py"]),
        (
            "Test plugin runtime scripts",
            [
                "node",
                "--test",
                "plugins/remem/scripts/remem-runtime.test.js",
                "plugins/remem/apps/remem/request-security.test.js",
                "plugins/remem/apps/remem/server.test.js",
                "npm/remem/scripts/install.test.js",
            ],
        ),
        ("Check version bump", ["python3", "scripts/ci/check_version_bump.py", base, head]),
        ("Run cargo fmt --check", ["cargo", "fmt", "--check"]),
        (
            "Check remem-hook without eval/onnx",
            ["cargo", "check", "--no-default-features", "--bin", "remem-hook"],
        ),
        (
            "Run cargo clippy --all-targets -- -D warnings",
            ["cargo", "clippy", "--all-targets", "--", "-D", "warnings"],
        ),
    ]


def full_steps() -> list[tuple[str, list[str]]]:
    return [
        ("Run native web API smoke", ["scripts/smoke_native_web_api.sh"]),
        (
            "Run extraction baseline gate",
            ["cargo", "run", "--", "eval-extraction", "--json", "--check-baseline"],
        ),
    ]


def positive_int(value: str) -> int:
    """Parse a positive integer CLI value with an actionable error."""
    try:
        parsed = int(value)
    except ValueError as exc:
        raise argparse.ArgumentTypeError("must be a positive integer") from exc
    if parsed <= 0:
        raise argparse.ArgumentTypeError("must be a positive integer")
    return parsed


def nextest_available() -> bool:
    return shutil.which("cargo-nextest") is not None


def cargo_test_command(test_threads: int) -> list[str]:
    """Prefer one process per test: threads in one process contend on SQLite's global lock."""
    features = ["--no-default-features", "--features", "local-onnx"]
    if nextest_available():
        return [
            "cargo", "nextest", "run", *features,
            "--no-fail-fast", "--test-threads", str(test_threads),
        ]
    print(
        "\ncargo-nextest is not installed; using the much slower `cargo test`. "
        "Install it with `cargo install cargo-nextest --locked`.",
        flush=True,
    )
    return ["cargo", "test", *features, "--", "--test-threads", str(test_threads)]


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description=(
            "Run the pull_request CI gates locally and report every failing gate "
            "instead of stopping at the first failure."
        )
    )
    parser.add_argument("--base", default="origin/main", help="Base ref for PR diff checks")
    parser.add_argument("--head", default="HEAD", help="Head ref for PR diff checks")
    parser.add_argument("--pr-body-file", help="File containing the intended PR body")
    parser.add_argument("--pr-title", help="Optional PR title for lifecycle checks")
    parser.add_argument(
        "--skip-pr-body-checks",
        action="store_true",
        help="Skip PR-body-dependent checks when no PR body exists yet",
    )
    parser.add_argument(
        "--fast",
        action="store_true",
        help=(
            "Run fast/mechanical gates only; omit native API smoke, eval, "
            "and the Rust test suite"
        ),
    )
    parser.add_argument(
        "--cargo-test-threads",
        type=positive_int,
        default=DEFAULT_CARGO_TEST_THREADS,
        metavar="N",
        help=(
            "Number of Rust tests the local full preflight runs at once "
            f"(default: {DEFAULT_CARGO_TEST_THREADS})"
        ),
    )
    return parser.parse_args()


def print_summary(results: list[StepResult]) -> int:
    print("\n== Summary")
    failed = 0
    for item in results:
        suffix = f" - {item.detail}" if item.detail else ""
        print(f"{item.status:4} {item.name}{suffix}")
        if item.status == "FAIL":
            failed += 1
    if failed:
        print(f"\npreflight failed: {failed} gate(s) failed")
        return 1
    print("\npreflight passed")
    return 0


def main() -> int:
    args = parse_args()
    results: list[StepResult] = []

    for name, command in fast_steps(args.base, args.head):
        results.append(run(name, command))

    results.append(run_dsh_lifecycle())

    add_pr_body_steps(results, args, args.base, args.head)

    if not args.fast:
        for name, command in full_steps():
            results.append(run(name, command))
        (ROOT / "target").mkdir(exist_ok=True)
        with tempfile.TemporaryDirectory(
            prefix="remem-preflight-", dir=ROOT / "target"
        ) as raw_tmp:
            tmp = Path(raw_tmp)
            shutil.copytree(ROOT / "eval", tmp / "eval")
            platform_key = (sys.platform, platform.machine())
            report_suffix = {
                ("darwin", "arm64"): "",
                ("darwin", "x86_64"): "-x86_64-apple-darwin",
                ("linux", "x86_64"): "-linux-x86_64",
                ("linux", "aarch64"): "-aarch64-unknown-linux-gnu",
            }.get(platform_key)
            evidence = StepResult(
                "Generate current security evidence in ignored eval workspace",
                "FAIL",
                f"unsupported platform: {platform_key[0]}/{platform_key[1]}",
            ) if report_suffix is None else run(
                "Generate current security evidence in ignored eval workspace",
                [
                    "cargo", "run", "--locked", "--", "bench", "memory",
                    "--suite", "adversarial-policy", "--condition", "remem_default",
                    "--root", "eval/public",
                    "--artifact-prefix", f"memory/artifacts/adversarial-policy-v2{report_suffix}",
                    "--json-out", f"eval/public/memory/reports/adversarial-policy-v2{report_suffix}.json",
                ],
                cwd=tmp,
            )
            results.append(evidence)
            if evidence.status != "PASS":
                results.append(
                    run(
                        "Run production cargo tests without eval",
                        cargo_test_command(args.cargo_test_threads),
                    )
                )
                return print_summary(results)
            results.append(
                run(
                    "Run eval regression gates",
                    ["cargo", "run", "--", "eval-gates", "--json-out", str(tmp / "eval-gates.json")],
                    cwd=tmp,
                )
            )
            results.append(
                run_expected_failure(
                    "Prove eval gate blocks constructed regression",
                    [
                        "cargo",
                        "run",
                        "--",
                        "eval-gates",
                        "--simulate-golden-regression",
                        "--json-out",
                        str(tmp / "eval-gates-regression.json"),
                    ],
                    "golden.slice.temporal.hit_at_k regressed",
                    tmp / "eval-gates-regression.log",
                    cwd=tmp,
                )
            )
            results.append(
                run_expected_failure(
                    "Prove capacity gate blocks constructed regression",
                    [
                        "cargo",
                        "run",
                        "--",
                        "eval-gates",
                        "--simulate-capacity-regression",
                        "--json-out",
                        str(tmp / "eval-gates-capacity-regression.json"),
                    ],
                    "capacity.degradation.fused.recall_at_k_loss increased",
                    tmp / "eval-gates-capacity-regression.log",
                    cwd=tmp,
                )
            )
        results.append(
            run(
                "Run production cargo tests without eval",
                cargo_test_command(args.cargo_test_threads),
            )
        )

    return print_summary(results)


if __name__ == "__main__":
    sys.exit(main())
