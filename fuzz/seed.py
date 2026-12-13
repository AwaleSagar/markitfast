"""Copy the checked-in fixtures to disposable libFuzzer corpora under tmp."""

import json
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
FIXTURES = ROOT / "tests/fixtures"
CORPUS = ROOT / "tmp/fuzz"
extensions = (ROOT / "fuzz/formats.txt").read_text().split()
for target in ("detect", "convert"):
    (CORPUS / target).mkdir(parents=True, exist_ok=True)
for item in json.loads((FIXTURES / "manifest.json").read_text())["fixtures"]:
    path = FIXTURES / item["path"]
    name = item["path"].replace("/", "-")
    data = path.read_bytes()
    ext = path.suffix[1:].lower()
    if item["format"] == "rss":
        ext = "atom" if "atom" in name else "rss"
    tag = bytes([extensions.index(ext)])
    (CORPUS / "detect" / name).write_bytes(data)
    (CORPUS / "convert" / name).write_bytes(tag + data)
