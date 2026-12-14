"""Write the PyPI copy of README.md with absolute links.

PyPI renders a package's README without the repository around it, so relative
links and images (docs/images/logo.svg, docs/USAGE.md, ...) break there. This
script rewrites them to point at GitHub and writes crates/markitfast-py/README.md,
which pyproject.toml uses as the package description.

Usage, from the repository root:

    python scripts/pypi_readme.py            # regenerate
    python scripts/pypi_readme.py --check    # fail if it is outdated
"""

import argparse
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SOURCE = ROOT / "README.md"
OUTPUT = ROOT / "crates/markitfast-py/README.md"
REPO = "https://github.com/AwaleSagar/markitfast"
BLOB = f"{REPO}/blob/main/"
RAW = f"{REPO}/raw/main/"
HEADER = "<!-- Generated from README.md by scripts/pypi_readme.py; edit README.md instead. -->\n"

IMAGE_EXT = (".png", ".svg", ".jpg", ".jpeg", ".gif", ".webp")


def check_headline(text):
    """Fail unless the first speedup claim, above the CLI charts, is the Python API figure.

    The CLI multiple is mostly Python startup, so it must not lead (issue #14).
    """
    lines = text.splitlines()
    first = next((i for i, line in enumerate(lines) if "×" in line), len(lines))
    chart = next((i for i, line in enumerate(lines) if "markitfast-vs-markitdown" in line), len(lines))
    if first >= chart or "Python API" not in lines[first]:
        sys.exit("README.md: the first speedup claim must come before the charts and cite the Python API figure.")


def absolute(target):
    if re.match(r"^[a-z][a-z0-9+.-]*:", target) or target.startswith("//"):
        return target  # already absolute (https:, mailto:, ...)
    if target.startswith("#"):
        return REPO + target  # in-page anchors point at the GitHub README
    base = RAW if target.split("#")[0].lower().endswith(IMAGE_EXT) else BLOB
    return base + target.removeprefix("./")


def convert(text):
    text = re.sub(r'(\b(?:src|href)=")([^"]+)(")', lambda m: m[1] + absolute(m[2]) + m[3], text)
    text = re.sub(r"(\]\()([^)\s]+)(\))", lambda m: m[1] + absolute(m[2]) + m[3], text)
    return HEADER + text


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args()
    source = SOURCE.read_text(encoding="utf-8")
    check_headline(source)
    text = convert(source)
    if args.check:
        if not OUTPUT.is_file() or OUTPUT.read_text(encoding="utf-8") != text:
            sys.exit("crates/markitfast-py/README.md is outdated. Run scripts/pypi_readme.py.")
        print("PyPI README is up to date.")
        return
    OUTPUT.write_text(text, encoding="utf-8", newline="\n")
    print(f"wrote {OUTPUT.relative_to(ROOT)}")


if __name__ == "__main__":
    main()
