"""Direct pytest could silently exercise an installed Microsoft package instead."""

from pathlib import Path

import pytest


def pytest_collectstart(collector):
    if collector.path.is_relative_to(Path(__file__).parent / "markitdown"):
        raise pytest.UsageError(
            "Use python -I tests/upstream/check.py for the pinned suite"
        )
