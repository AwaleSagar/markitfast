# Microsoft MarkItDown compatibility check

The reference is [v0.1.10 at 06dd724](https://github.com/microsoft/markitdown/tree/06dd724d5ea980f03a25de87a02f5d25c68addd3/packages/markitdown/tests).
The 19 original test modules, three Python support files and upstream README
are unchanged under [markitdown/tests](markitdown/tests). See [Microsoft's MIT
license](markitdown/LICENSE). The remaining 47 files under `test_files/` come
from the ignored checkout to avoid redistributing third-party documents.
[SHA256SUMS](SHA256SUMS) covers all 70 files and the license.

## Run from the repository root

Use a clean Python 3.12 environment with Rust on PATH. The first command is
only for a checkout missing `tmp/markitdown`. Use a disposable environment.
Some upstream tests access external URLs or paid APIs when credentials are
present. CI receives no service keys.

```sh
git clone --depth 1 --branch v0.1.10 https://github.com/microsoft/markitdown.git tmp/markitdown
python3.12 -m venv tmp/upstream-venv
. tmp/upstream-venv/bin/activate
python -m pip install -r tests/upstream/requirements.txt
python -IB tests/upstream/test_guard.py
python -I tests/upstream/check.py
```

Only the last command tests compatibility. It builds a fresh locked wheel
and exposes its `markitfast` package as `markitdown` in a temporary directory
for library and CLI imports. No missing API is filled in. The installed
Microsoft package is rejected. Direct pytest runs cannot certify a result.

## Strict compatibility verdict

- [cases.txt](cases.txt) contains the sorted, complete 1,366 pytest node IDs
  collected from 487 test functions with pytest 8.4.2 on CPython 3.12.
  Each ID must occur once and pass setup, call and teardown in order.
- Exit zero requires a complete report and a successful pytest exit.
  Missing cases, duplicates, skips, xfails, unexpected passes, deselection,
  collection errors and changed inputs fail the check. A traceback during
  collection means those cases have no result. Never count them as passes.
- Upstream has mutually exclusive Windows and POSIX tests and conditionally
  skips network, LLM and ExifTool tests. An unchanged single-host run will
  remain incomplete even after the API is ported. The strict check intentionally
  stays red in that situation. A future cross-platform report would need proof
  of an actual pass for every case and must retain all failures.

## Offline regression check

The [workflow](../../.github/workflows/upstream.yml) also builds a fresh wheel
and collects all 1,366 cases. To reproduce its Linux verdict in the same
environment, install ExifTool, FFmpeg and FLAC, then run
`env -u OPENAI_API_KEY GITHUB_ACTIONS=true python -I tests/upstream/check.py --ci`.

Upstream disables 45 network and speech cases on Actions. Another 14 require
Windows and one requires an OpenAI key. CI accepts a skip only for these
specific pinned IDs, only during setup and only with a successful teardown.
Every other case must pass, including the ExifTool test. The job summary
reports actual passes and skips separately. A green job still leaves the
strict 1,366-pass compatibility target open.

The integrity job compares the imported source to Microsoft's pinned commit.
The [policy lock](../../.github/upstream-policy.lock) records the Git objects
for this directory and the workflow. CI compares the lock to the base revision
and checks it against `git ls-tree HEAD -- .github/workflows/upstream.yml tests/upstream`.
Keep new project tests outside this directory.

## Trust boundary

These checks detect changes relative to a trusted runner. Anyone who controls
the runner, the workflow or the Python process can still misrepresent results.
Keep the policy under independent review. For merge enforcement, protect
`main`, require trusted checks, restrict bypass and review changes to
`tests/upstream/` and the workflow outside the candidate branch. Requiring the
full suite now would block all merges. Local changes alone cannot enforce
remote repository settings.

For a deliberate reference upgrade, independently verify the new upstream
commit, diff all source and fixture files, and collect node IDs in a separate
reference environment with the pinned Microsoft package. Review the added
and removed IDs before replacing the inventory, hashes and workflow pin
through an authorized policy update. Never regenerate them from the candidate.
