"""Negative controls for the compatibility check. Run with python -IB."""

import contextlib
import io
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import check


class IntegrityTests(unittest.TestCase):
    def test_pinned_snapshot(self):
        self.assertEqual(len(check.inventory()), 1366)
        check.verify(check.originals())

    def test_mutations(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            check.verify(check.originals(), root)
            for name in (
                "tests/test_csv.py",
                "tests/_test_vectors.py",
                "tests/test_files/test.pdf",
                "tests/test_files/expected_outputs/test.md",
            ):
                with self.subTest(name=name):
                    path = root / name
                    data = path.read_bytes()
                    path.write_bytes(data + b" ")
                    with self.assertRaisesRegex(ValueError, "SHA-256"):
                        check.verify(check.files(root))
                    path.unlink()
                    with self.assertRaisesRegex(ValueError, "missing"):
                        check.verify(check.files(root))
                    path.write_bytes(data)
            (root / "conftest.py").touch()
            with self.assertRaisesRegex(ValueError, "unexpected"):
                check.verify(check.files(root))

    def test_filters_and_optimization_rejected(self):
        for flags, args, env in [
            ([], ["-k", "csv"], {}),
            (["-O"], [], {}),
            ([], [], {"PYTEST_ADDOPTS": "--collect-only"}),
            ([], [], {"PYTEST_PLUGINS": "untrusted"}),
        ]:
            with self.subTest(flags=flags, args=args, env=env):
                result = subprocess.run(
                    [sys.executable, "-I", *flags, check.__file__, *args],
                    check=False,
                    env={**os.environ, **env},
                    text=True,
                    capture_output=True,
                )
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("FAIL:", result.stderr)


class VerdictTests(unittest.TestCase):
    def verdict(
        self, events=check.PHASES, collected=("case",), issues=(), status=0, **policy
    ):
        report = {
            "collected": collected,
            "issues": issues,
            "events": [("case", phase, result) for phase, result in events],
        }
        with contextlib.redirect_stdout(io.StringIO()):
            return check.evaluate(["case"], report, status, **policy)

    def test_ci_exceptions_match_only_pinned_environmental_cases(self):
        skips = check.ci_skips(check.inventory())
        self.assertEqual(len(skips), 60)
        self.assertIn("tests/test_cli_vectors.py::test_convert_url[test_vector0]", skips)
        self.assertNotIn("tests/test_image.py::test_markitdown_exiftool", skips)
        self.assertNotIn("tests/test_module_misc.py::test_speech_transcription_uses_https", skips)
        with self.assertRaisesRegex(ValueError, "inventory"):
            check.ci_skips(["tests/test_module_misc.py::test_markitdown_llm"])

    def test_ci_skips_are_neither_passes_nor_a_count_allowance(self):
        skip = [("setup", "skipped"), ("teardown", "passed")]
        self.assertFalse(self.verdict(skip))
        self.assertFalse(self.verdict(skip, allowed_skips={"other"}))
        self.assertTrue(self.verdict(skip, allowed_skips={"case"}))
        for events in (
            skip[:1],
            skip * 2,
            [("setup", "skipped"), ("teardown", "failed")],
            [("setup", "passed"), ("call", "skipped"), ("teardown", "passed")],
            [("setup", "xfail/xpass"), ("teardown", "passed")],
        ):
            with self.subTest(events=events):
                self.assertFalse(self.verdict(events, allowed_skips={"case"}))
        for overrides in (
            {"status": 1}, {"issues": ["deselected"]}, {"collected": []},
            {"collected": ["case", "case"]}, {"collected": ["case", "extra"]},
        ):
            with self.subTest(overrides=overrides):
                self.assertFalse(self.verdict(skip, allowed_skips={"case"}, **overrides))

    def test_only_complete_run_passes(self):
        self.assertTrue(self.verdict())
        self.assertFalse(self.verdict(status=1))
        self.assertFalse(self.verdict(issues=["deselected"]))
        for collected in ([], ["case", "case"], ["other"], ["case", "extra"]):
            self.assertFalse(self.verdict(collected=collected))

    def test_bad_phase_cannot_pass_even_with_exit_zero(self):
        self.assertFalse(self.verdict(events=[]))
        self.assertFalse(self.verdict(events=check.PHASES * 2))
        for index, (phase, _) in enumerate(check.PHASES):
            for outcome in ("failed", "skipped", "xfail/xpass", None):
                events = check.PHASES.copy()
                if outcome:
                    events[index] = (phase, outcome)
                else:
                    del events[index]
                with self.subTest(phase=phase, outcome=outcome):
                    self.assertFalse(self.verdict(events=events))


if __name__ == "__main__":
    unittest.main()
