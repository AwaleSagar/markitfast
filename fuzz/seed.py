"""Copy the checked-in fixtures to disposable libFuzzer corpora under tmp."""

import json
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
FIXTURES = ROOT / "tests/fixtures"
CORPUS = ROOT / "tmp/fuzz"
extensions = (ROOT / "fuzz/formats.txt").read_text().split()
for target in ("detect", "convert", "ocr_decode", "ocr_engine"):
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

# The OCR targets read a short header first; see fuzz_targets/ocr_*.rs.
for path in sorted((ROOT / "crates/markitfast-ocr/tests/data").glob("*.jpg")):
    (CORPUS / "ocr_decode" / path.name).write_bytes(bytes([0, 0, 0, 0]) + path.read_bytes())
# One eight-pixel fax row: 2 white, 3 black, 3 white (Group 3), then a blank Group 4 row.
(CORPUS / "ocr_decode" / "g3").write_bytes(bytes([1, 1, 3, 0]) + bytes([0x7A, 0x07, 0xA0, 0x7A]))
(CORPUS / "ocr_decode" / "g4").write_bytes(bytes([2, 1, 3, 0]) + bytes([0xE0, 0x01, 0x00, 0x10]))
for selector in (3, 4, 5):
    (CORPUS / "ocr_decode" / f"raw{selector}").write_bytes(bytes([selector, 1, 2, 0]) + bytes(48))
(CORPUS / "ocr_engine" / "stripes").write_bytes(bytes([200, 100]) + bytes([255] * 37 + [0] * 5))
(CORPUS / "ocr_engine" / "blank").write_bytes(bytes([60, 60, 255]))
