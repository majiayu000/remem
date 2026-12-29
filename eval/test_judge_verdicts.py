"""Offline contract for manual QA judge outputs in both benchmark runners."""

import importlib.util
import unittest
from pathlib import Path
from unittest.mock import patch


ROOT = Path(__file__).resolve().parent
RUNNERS = ("local/run_local_eval.py", "locomo/run_locomo.py")


class JudgeVerdictTests(unittest.TestCase):
    def test_only_an_explicit_correct_verdict_scores_one(self):
        replies = {
            '{"label": "CORRECT"}': 1,
            '{"label": "WRONG"}': 0,
            ' correct ': 1,
            'wrong': 0,
            '```json\n{"label":"CORRECT"}\n```': 1,
            '```\nCORRECT\n```': 1,
            'INCORRECT': 0,
            'not correct': 0,
            'The answer is incorrect.': 0,
            '{"label":"INCORRECT"': 0,
            '{"reason":"correct but no verdict"}': 0,
            'null': 0,
            'true': 0,
            '42': 0,
            '["CORRECT"]': 0,
            '"CORRECT"': 0,
            '{"label":["CORRECT"]}': 0,
            '': 0,
        }
        for relative in RUNNERS:
            path = ROOT / relative
            spec = importlib.util.spec_from_file_location(path.stem, path)
            runner = importlib.util.module_from_spec(spec)
            spec.loader.exec_module(runner)
            for reply, expected in replies.items():
                with self.subTest(runner=relative, reply=reply):
                    with patch.object(runner, "llm_generate", return_value=reply):
                        self.assertEqual(
                            runner.judge_answer(None, "question", "gold", "answer", "fake"),
                            expected,
                        )


if __name__ == "__main__":
    unittest.main()
