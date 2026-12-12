"""Private pytest subprocess for check.py. Its exit code alone is insufficient."""

import importlib.util
import json
import sys
from pathlib import Path

import pytest


class Recorder:
    def __init__(self):
        self.collected = []
        self.events = []
        self.issues = []

    def pytest_collection_finish(self, session):
        self.collected = [item.nodeid for item in session.items]

    def pytest_collectreport(self, report):
        if not report.passed:
            self.issues.append(f"collection {report.outcome}: {report.nodeid}")

    def pytest_deselected(self, items):
        self.issues.extend(f"deselected: {item.nodeid}" for item in items)

    def pytest_runtest_logreport(self, report):
        outcome = "xfail/xpass" if hasattr(report, "wasxfail") else report.outcome
        self.events.append((report.nodeid, report.when, outcome))


def main():
    work = Path.cwd()
    sys.path.insert(0, str(work))
    spec = importlib.util.find_spec("markitdown")
    if spec is None or spec.origin != str(work / "markitdown/__init__.py"):
        sys.exit("unexpected markitdown import origin")
    suite = work / "suite"
    recorder = Recorder()
    status = pytest.main(
        [
            "-c",
            str(work / "pytest.ini"),
            f"--rootdir={suite}",
            "--noconftest",
            "-p",
            "no:cacheprovider",
            "--continue-on-collection-errors",
            "-q",
            "-ra",
            "--tb=short",
            str(suite / "tests"),
        ],
        plugins=[recorder],
    )
    (work / "report.json").write_text(json.dumps(vars(recorder)), encoding="utf-8")
    return status


if __name__ == "__main__":
    sys.exit(main())
