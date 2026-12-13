"""Verify the pinned suite against a fresh wheel, with a separate offline CI verdict."""

import hashlib
import importlib.util
import json
import os
import shutil
import subprocess
import sys
import tempfile
from collections import Counter, defaultdict
from pathlib import Path
from zipfile import ZipFile

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
FIXTURES = ROOT / "tmp/markitdown/packages/markitdown/tests/test_files"
MANIFEST = "9cfd2c0b99e9d2da2faa4fa1952f95ab38449649846e8e054d13e0d4782cfc69"
INVENTORY = "94faadd7104702a3119d2a1d85f1e002ea22f166ea280736994f4400912d8cf9"
RECORDER = "004dfb0a05425e713e33539c4686d092bb28f28dc776919f46332cf6c17a352d"
REQUIREMENTS = "9bd69a2d6b088a3edae5f8c6358e94db28d8d4e33f713fcb118ab0028a9e34f6"
PHASES = [("setup", "passed"), ("call", "passed"), ("teardown", "passed")]
SKIPPED_SETUP = [("setup", "skipped"), ("teardown", "passed")]

# These are the upstream skipif decorators active on credential-free POSIX
# Actions runners. Match functions exactly, including all their pinned parameters.
CI_SKIP_FUNCTIONS = {
    "tests/test_cli_vectors.py::test_convert_url": 20,
    "tests/test_module_vectors.py::test_convert_http_uri": 23,
    "tests/test_pdf.py::test_markitdown_remote": 1,
    "tests/test_module_misc.py::test_speech_transcription": 1,
    "tests/test_module_misc.py::test_markitdown_llm": 1,
    "tests/test_module_misc.py::test_windows_local_drive_uri": 10,
    "tests/test_module_misc.py::test_exiftool_found_in_windows_directory_of_any_case": 4,
}


def ci_skips(expected):
    functions = {node: node.partition("[")[0] for node in expected}
    skips = {node for node, name in functions.items() if name in CI_SKIP_FUNCTIONS}
    if Counter(functions[node] for node in skips) != CI_SKIP_FUNCTIONS:
        raise ValueError("offline CI skip policy does not match the pinned inventory")
    return skips


def checked_bytes(path, digest):
    if path.is_symlink() or not path.is_file():
        raise ValueError(f"missing or invalid file: {path}")
    data = path.read_bytes()
    if hashlib.sha256(data).hexdigest() != digest:
        raise ValueError(f"SHA-256 mismatch: {path}")
    return data


def inventory():
    checked_bytes(HERE / "run_pytest.py", RECORDER)
    checked_bytes(HERE / "requirements.txt", REQUIREMENTS)
    ids = checked_bytes(HERE / "cases.txt", INVENTORY).decode().splitlines()
    if len(ids) != len(set(ids)) or len(ids) != 1366:
        raise ValueError("invalid case inventory")
    return ids


def files(directory, prefix=""):
    if directory.is_symlink() or not directory.is_dir():
        raise ValueError(f"missing or invalid directory: {directory}")
    for path in directory.rglob("*"):
        if path.is_symlink():
            raise ValueError(f"unexpected symbolic link: {path}")
        if not path.is_dir():
            yield prefix + path.relative_to(directory).as_posix(), path


def verify(sources, destination=None):
    manifest = checked_bytes(HERE / "SHA256SUMS", MANIFEST).decode().splitlines()
    expected = {
        name: digest for digest, name in (line.split("  ", 1) for line in manifest)
    }
    actual = {}
    for name, path in sources:
        if name in actual:
            raise ValueError(f"duplicate input: {name}")
        actual[name] = path
    if actual.keys() != expected.keys():
        raise ValueError(
            f"unexpected or missing paths: {sorted(actual.keys() ^ expected.keys())}"
        )
    for name, digest in expected.items():
        data = checked_bytes(actual[name], digest)
        if destination:
            target = destination / name
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_bytes(data)


def originals():
    if (HERE / "markitdown/tests/test_files").exists():
        raise ValueError("fixtures must come from the pinned reference checkout")
    yield from files(HERE / "markitdown")
    yield from files(FIXTURES, "tests/test_files/")


def build_candidate(work):
    # Never run a reference distribution or a stale editable install.
    if importlib.util.find_spec("markitdown") is not None:
        raise ValueError("use a clean environment without markitdown installed")
    subprocess.run(
        [
            sys.executable,
            "-I",
            "-m",
            "maturin",
            "build",
            "--locked",
            "--interpreter",
            sys.executable,
            "--manifest-path",
            "crates/markitfast-py/Cargo.toml",
            "--out",
            str(work),
        ],
        cwd=ROOT,
        check=True,
    )
    (wheel,) = work.glob("markitfast-*.whl")
    print(
        f"Candidate {wheel.name} SHA-256 {hashlib.sha256(wheel.read_bytes()).hexdigest()}",
        flush=True,
    )
    # Expose the wheel's own package under the upstream name for imports and
    # python -m markitdown. Missing modules must remain real import errors.
    with ZipFile(wheel) as archive:
        for name in archive.namelist():
            if name.startswith("markitfast/"):
                archive.extract(name, work)
    package = work / "markitfast"
    if not (package / "__init__.py").is_file():
        raise ValueError("wheel has no markitfast package")
    shutil.copytree(package, work / "markitdown")


def evaluate(expected, report, status, *, allowed_skips=frozenset(), summary_path=None):
    """Count only full, unique setup/call/teardown sequences as passes."""
    collected = Counter(report["collected"])
    phases = defaultdict(list)
    for node, phase, outcome in report["events"]:
        phases[node].append((phase, outcome))
    passed = sum(collected[n] == 1 and phases[n] == PHASES for n in expected)
    skipped = {n for n in expected if collected[n] == 1 and phases[n] == SKIPPED_SETUP}
    missing = Counter(expected) - collected
    extra = collected - Counter(expected)
    unexpected = phases.keys() - set(expected)
    print(
        f"Upstream: {passed}/{len(expected)} fully passed, "
        f"{sum(missing.values())} missing, {sum(extra.values())} extra or duplicate, "
        f"{len(report['issues'])} collection or selection issues, pytest exit {status}"
    )
    for reason in report["issues"]:
        print(reason)
    if skipped - allowed_skips:
        print("Unexpected skips:", sorted(skipped - allowed_skips))
    if allowed_skips:
        summary = (
            f"Offline CI: {passed}/{len(expected)} passed, "
            f"{len(skipped & allowed_skips)} expected skips, "
            f"{len(skipped - allowed_skips)} unexpected skips. "
            "Full compatibility requires all cases to pass."
        )
        print(summary)
        if summary_path:
            with open(summary_path, "a", encoding="utf-8") as output:
                print(summary, file=output)
    if missing or extra or unexpected:
        print(
            "Examples of inventory differences:",
            list(missing)[:3],
            list(extra)[:3],
            sorted(unexpected)[:3],
        )
    return (
        status == 0
        and passed + len(skipped & allowed_skips) == len(expected)
        and not extra
        and not unexpected
        and not report["issues"]
    )


def main():
    offline_ci = sys.argv[1:] == ["--ci"]
    if (sys.argv[1:] and not offline_ci) or not sys.flags.isolated or not __debug__:
        raise ValueError(
            "run python -I tests/upstream/check.py without filters or optimization"
        )
    for key in ("PYTEST_ADDOPTS", "PYTEST_PLUGINS", "PYTHONOPTIMIZE"):
        if os.environ.get(key):
            raise ValueError(f"unset {key} for the upstream check")
    expected = inventory()
    if offline_ci and (
        os.name != "posix"
        or not os.environ.get("GITHUB_ACTIONS")
        or os.environ.get("OPENAI_API_KEY")
    ):
        raise ValueError("--ci requires a POSIX Actions environment without an API key")
    allowed_skips = ci_skips(expected) if offline_ci else set()
    with tempfile.TemporaryDirectory(prefix="markitfast-upstream-") as directory:
        work = Path(directory)
        suite = work / "suite"
        verify(originals(), suite)
        print("Verified 70 upstream files and Microsoft license.", flush=True)
        build_candidate(work)
        verify(files(suite))
        config = work / "pytest.ini"
        config.write_text("[pytest]\n", encoding="utf-8")
        # The child writes a new complete report only after pytest returns.
        # An early exit, even with status zero, cannot satisfy the parent.
        recorder = work / "run_pytest.py"
        recorder.write_bytes(checked_bytes(HERE / "run_pytest.py", RECORDER))
        result = subprocess.run(
            [sys.executable, "-IB", str(recorder)],
            check=False,
            cwd=work,
            env={
                **os.environ,
                "PYTEST_DISABLE_PLUGIN_AUTOLOAD": "1",
                "PYTHONPATH": str(work),
                "PYTHONDONTWRITEBYTECODE": "1",
                "PYTHONNOUSERSITE": "1",
            },
        )
        checked_bytes(recorder, RECORDER)
        verify(files(suite))
        verify(originals())
        if inventory() != expected:
            raise ValueError("case inventory changed during the run")
        report = json.loads((work / "report.json").read_text(encoding="utf-8"))
        if not evaluate(
            expected,
            report,
            result.returncode,
            allowed_skips=allowed_skips,
            summary_path=os.environ.get("GITHUB_STEP_SUMMARY"),
        ):
            if offline_ci:
                raise ValueError("upstream offline CI regression check failed")
            raise ValueError("upstream compatibility is incomplete")


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        sys.exit(f"FAIL: {error}")
