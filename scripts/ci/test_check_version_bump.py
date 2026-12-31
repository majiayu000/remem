"""Exercise version checks across Git rename detection, using no external repository."""

from pathlib import Path
import os
import subprocess
import sys
from tempfile import TemporaryDirectory
import unittest


CHECK = Path(__file__).with_name("check_version_bump.py").resolve()


class RenamedInputTests(unittest.TestCase):
    def check_move(self, source, target, expected, bump=False):
        with TemporaryDirectory() as directory:
            root = Path(directory)
            env = {
                "PATH": os.environ["PATH"],
                "HOME": directory,
                "GIT_CONFIG_NOSYSTEM": "1",
                "GIT_CONFIG_GLOBAL": os.devnull,
            }

            def git(*args):
                return subprocess.check_output(
                    ["git", *args], cwd=root, env=env, text=True
                ).strip()

            def commit():
                git("-c", "user.name=Fixture", "-c", "user.email=test@example.invalid",
                    "commit", "-qm", "fixture")

            git("init", "-q", "--template=")
            git("config", "diff.renames", "true")
            manifest = root / "Cargo.toml"
            manifest.write_text('[package]\nversion="1.0.0"\n', encoding="utf-8")
            old, new = root / source, root / target
            old.parent.mkdir(exist_ok=True)
            old.write_text("fixture\n", encoding="utf-8")
            git("add", ".")
            commit()
            base = git("rev-parse", "HEAD")
            new.parent.mkdir(exist_ok=True)
            git("mv", source, target)
            if bump:
                manifest.write_text('[package]\nversion="1.0.1"\n', encoding="utf-8")
                git("add", "Cargo.toml")
            for head in ("WORKTREE", "HEAD"):
                if head == "HEAD":
                    commit()
                with self.subTest(source=source, target=target, bump=bump, head=head):
                    result = subprocess.run(
                        [sys.executable, str(CHECK), base, head], cwd=root, env=env,
                        capture_output=True, text=True,
                    )
                    self.assertEqual(result.returncode, expected, result.stdout + result.stderr)
                    if expected:
                        self.assertIn("without a Cargo.toml package.version increase", result.stderr)

    def test_move_out_of_trigger_set(self):
        for source in ("src/example.rs", "migrations/001.sql", "Cargo.lock"):
            self.check_move(source, "docs/archive", 1)

    def test_quoted_git_names_still_require_a_bump(self):
        self.check_move("migrations/修复.sql", "docs/archive", 1)
        self.check_move("src/模块.rs", "docs/archive", 0, bump=True)
        self.check_move("docs/旧", "docs/新", 0)

    @unittest.skipIf(os.name == "nt", "Windows filenames cannot contain a newline")
    def test_newline_in_added_source_path(self):
        self.check_move("docs/template", "src/multi\nline.rs", 1)

    def test_allowed_moves(self):
        self.check_move("src/example.rs", "docs/example.rs", 0, bump=True)
        self.check_move("docs/old", "docs/new", 0)


if __name__ == "__main__":
    unittest.main()
