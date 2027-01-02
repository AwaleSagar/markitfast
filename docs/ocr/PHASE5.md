# Phase 5: Release Gate

**Status: released as opt-in in 0.2.0; not the default.** The engine meets every
criterion we could measure on simulated pages, but not yet on real scans, so plain
`--ocr` still runs Tesseract. Use `--ocr=builtin` to choose this engine.

| Criterion | Result | Status |
|---|---|---|
| At most 0.3 points more words wrong than Python, every group | Equal or better in all four groups | **PASS** |
| At least 25% fewer words wrong than Tesseract on real scans | 24% fewer on 16 development scans; sealed scans not scored | **NOT MET** |
| No more numbers wrong than Tesseract on real scans | 12.6% against 31.8% on 16 development scans; sealed scans not scored | **MET SO FAR** |
| No page group more than 1 point worse than Tesseract | Better in all four simulated groups. On real scans, worse on letters (6.8 points) and the invoice (11 points) | **NOT MET** |
| No text on blank pages | None on 3 pages | **PASS** |
| Two-column pages in order | 6 of 6 | **PASS** |
| No slower than Tesseract on real scans, with startup | 4.3× faster on 16 development scans | **MET SO FAR** |
| At most 600 MB peak memory | 359 MB on the Mac, 191 MB on the Raspberry Pi 5 | **PASS** |
| At most 6 MB added | 4.93 MB | **PASS** |
| Default output unchanged | Same as `main` on 66 of 66 fixtures | **PASS** |

Figures and method: [BENCHMARKS.md](BENCHMARKS.md). Hardening results:
[PHASE4.md](PHASE4.md).

## Left to do

1. Fix small print on very large scans. [BENCHMARKS.md](BENCHMARKS.md#real-scans-development-pages)
   describes a trial setting.
2. Have a person spot-check the typed text of the [scans](SCANS.md).
3. Score the sealed scans once.
4. Decide whether plain `--ocr` uses this engine.
