"""Collect the licence notices of every Rust crate compiled into markitfast's binaries.

The CLI and the Python wheel statically link their Rust dependencies, so their
licences (MIT, Apache-2.0, BSD, MPL-2.0, ...) require the notices to ship with
binary copies. This script reads `cargo metadata` and the licence files each
crate publishes, and writes one plain-text file for release archives and wheels.

Usage, from the repository root (needs only Cargo and Python 3):

    python scripts/third_party_licenses.py                 # write the default outputs
    python scripts/third_party_licenses.py --check         # fail if they are outdated

Pass `--features` to cover optional features you build release binaries with.
"""

import argparse
import json
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
OUTPUTS = [ROOT / "THIRD_PARTY_LICENSES.txt", ROOT / "crates/markitfast-py/THIRD_PARTY_LICENSES.txt"]
BINARY_CRATES = ["markitfast", "markitfast-py"]
LICENSE_PREFIXES = ("license", "licence", "copying", "notice", "unlicense", "copyright")
MPL_NOTE = (
    "This crate is used unmodified under the Mozilla Public License 2.0. Its source\n"
    "code is available from crates.io and from the repository listed above.\n"
)

# Model weights and ported code inside markitfast-ocr, so not covered by a crate's own licence.
INDRA_NOTICE = """Datalab Indra Tiny (revision 3ad0f39b22b21028792139f257a80986b51ea51b)
Licence: Apache-2.0
Source: https://huggingface.co/datalab-to/indra-tiny
Repository: https://github.com/datalab-to/indra

The built-in OCR engine embeds these model weights, converted for RTen, and
ports code from indra-ocr 1.3.1. Copyright (c) Datalab. Licensed under the
Apache License, Version 2.0. markitfast changed both; see THIRD_PARTY_NOTICES.md."""


def metadata(features):
    cmd = ["cargo", "metadata", "--locked", "--format-version", "1"]
    if features:
        cmd += ["--features", ",".join(features)]
    return json.loads(subprocess.run(cmd, cwd=ROOT, check=True, capture_output=True, text=True).stdout)


def shipped_packages(meta):
    """Packages reachable from the binary crates through normal (non-dev, non-build) edges."""
    packages = {p["id"]: p for p in meta["packages"]}
    nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
    roots = [p["id"] for p in meta["packages"] if p["name"] in BINARY_CRATES and p["source"] is None]
    seen, stack = set(), list(roots)
    while stack:
        pid = stack.pop()
        if pid in seen:
            continue
        seen.add(pid)
        for dep in nodes[pid]["deps"]:
            if any(k["kind"] is None for k in dep["dep_kinds"]):
                stack.append(dep["pkg"])
    shipped = sorted(
        (packages[i] for i in seen if packages[i]["source"] is not None),
        key=lambda p: (p["name"], p["version"]),
    )
    has_ocr_engine = any(packages[i]["name"] == "markitfast-ocr" for i in seen)
    return shipped, has_ocr_engine


def licence_texts(package):
    folder = Path(package["manifest_path"]).parent
    files = sorted(
        f for f in folder.iterdir()
        if f.is_file() and f.name.lower().startswith(LICENSE_PREFIXES)
    )
    if package.get("license_file"):
        extra = folder / package["license_file"]
        if extra.is_file() and extra not in files:
            files.append(extra)
    return [(f.name, f.read_text(encoding="utf-8", errors="replace").strip()) for f in files]


MIT_TEMPLATE = """Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE."""


def shared_text(packages, spdx, names):
    """Full text of a licence, borrowed from a shipped crate that publishes it."""
    for p in packages:
        for name, text in licence_texts(p):
            if name.lower() in names and spdx in (p.get("license") or ""):
                return f"(Full {spdx} text, as published by {p['name']}.)\n\n{text}"
    return None


def fallback(package, packages):
    """Notice for a crate that declares a licence but publishes no licence file."""
    spdx = package.get("license") or ""
    if "MIT" in spdx.replace("MIT-0", ""):
        authors = ", ".join(package.get("authors") or []) or f"the {package['name']} authors"
        return (f"No licence file is published; the crate is used under the MIT licence.\n\n"
                f"MIT License\n\nCopyright (c) {authors}\n\n{MIT_TEMPLATE}")
    if "MPL-2.0" in spdx:
        text = shared_text(packages, "MPL-2.0", {"license", "license.md", "license.txt"})
        if text:
            return "No licence file is published; the MPL-2.0 text follows.\n\n" + text
    return None


def render(packages, has_ocr_engine):
    out = [
        "Third-party licences for markitfast binaries",
        "=" * 44,
        "",
        "The markitfast command-line tool and Python wheels include the Rust crates",
        "listed below. Each section gives the crate, its declared licence, its source",
        "and the licence files it publishes. markitfast's own licence is in LICENSE.",
        "Generated by scripts/third_party_licenses.py; do not edit by hand.",
        "",
        f"{len(packages)} crates:",
        "",
    ]
    out += [f"  {p['name']} {p['version']} ({p.get('license') or 'see licence file'})" for p in packages]
    missing = []
    for p in packages:
        out += ["", "-" * 78, f"{p['name']} {p['version']}", f"Licence: {p.get('license') or 'see below'}"]
        if p.get("repository"):
            out.append(f"Source: {p['repository']}")
        out.append(f"crates.io: https://crates.io/crates/{p['name']}/{p['version']}")
        if "MPL" in (p.get("license") or ""):
            out += ["", MPL_NOTE.rstrip()]
        texts = licence_texts(p)
        if not texts:
            notice = fallback(p, packages)
            if notice is None:
                missing.append(p["name"])
                notice = f"(No licence file published; the crate declares {p.get('license')!r}.)"
            out += ["", notice]
        for name, text in texts:
            out += ["", f"--- {name} ---", "", text]
    if has_ocr_engine:
        text = shared_text(packages, "Apache-2.0", {"license-apache", "license-apache.txt", "license-apache-2.0"})
        if text is None:
            sys.exit("No shipped crate publishes the Apache-2.0 text needed for the Indra Tiny notice.")
        out += ["", "-" * 78, INDRA_NOTICE, "", text]
    return "\n".join(out) + "\n", missing


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--features", nargs="*", default=[], help="extra workspace features to include")
    parser.add_argument("--check", action="store_true", help="fail if the outputs are missing or outdated")
    args = parser.parse_args()

    text, missing = render(*shipped_packages(metadata(args.features)))
    if args.check:
        stale = [str(o.relative_to(ROOT)) for o in OUTPUTS if not o.is_file() or o.read_text(encoding="utf-8") != text]
        if stale:
            sys.exit(f"Outdated third-party licences: {', '.join(stale)}. Run scripts/third_party_licenses.py.")
        print("Third-party licences are up to date.")
        return
    for o in OUTPUTS:
        o.write_text(text, encoding="utf-8", newline="\n")
        print(f"wrote {o.relative_to(ROOT)}")
    if missing:
        print(f"note: {len(missing)} crates publish no licence file: {', '.join(missing)}", file=sys.stderr)


if __name__ == "__main__":
    main()
