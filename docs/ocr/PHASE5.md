# Phase 5: Release Gate

**Status: released as opt-in in 0.2.0; not the default.** The engine meets every
criterion we could measure on simulated pages. Real scans are still missing, so plain
`--ocr` still runs Tesseract. Use `--ocr=builtin` to choose this engine.

| Criterion | Result | Status |
|---|---|---|
| At most 0.3 points more words wrong than Python, every group | Equal or better in all four groups | **PASS** |
| At least 25% fewer words wrong than Tesseract on real scans | Not measured. Simulated scans: 71% fewer | **PENDING** |
| No more numbers wrong than Tesseract on real scans | Not measured. Simulated scans: 7.6% against 20.2% | **PENDING** |
| No page group more than 1 point worse than Tesseract | Better in all four groups | **PASS** |
| No text on blank pages | None on 3 pages | **PASS** |
| Two-column pages in order | 6 of 6 | **PASS** |
| No slower than Tesseract on real scans, with startup | Not measured. Simulated scans: 2.3–4.1× faster on 53 pages | **PENDING** |
| At most 600 MB peak memory | 359 MB on the Mac, 191 MB on the Raspberry Pi 5 | **PASS** |
| At most 6 MB added | 4.93 MB | **PASS** |
| Default output unchanged | Same as `main` on 66 of 66 fixtures | **PASS** |

Figures and method: [BENCHMARKS.md](BENCHMARKS.md). Hardening results:
[PHASE4.md](PHASE4.md).

## Left to do

1. Approve and download the [scans](SCANS.md), then check their text by hand.
2. Measure the pending rows above on them.
3. Decide whether plain `--ocr` uses this engine.
