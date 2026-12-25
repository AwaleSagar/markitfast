#!/usr/bin/env python3
"""Generate the 53-page synthetic/dev OCR benchmark set.

Clean, path-parameterized port of ``tmp/ocr-ref/pages/make.py`` and
``tmp/ocr-ref/pages/real.py`` with no hardcoded absolute paths.
"""

from __future__ import annotations

import argparse
import io
from pathlib import Path
import random
import re

import numpy as np
from PIL import Image, ImageDraw, ImageFilter, ImageFont
import pypdfium2 as pdfium


DPI = 200

PDF_PAGES: list[tuple[str, list[int]]] = [
    ("test", [0]),
    ("RECEIPT-2024-TXN-98765_retail_purchase", [0]),
    ("REPAIR-2022-INV-001_multipage", [0, 1, 2]),
    ("SPARSE-2024-INV-1234_borderless_table", [0, 1]),
    ("masterformat_partial_numbering", [0]),
    ("movie-theater-booking-2024", [0]),
]

REPO_DOC_FILES = [
    "docs/USAGE.md",
    "README.md",
    "CONTRIBUTING.md",
    "SECURITY.md",
]

FONT_SPECS: list[tuple[str, int]] = [
    ("Times New Roman.ttf", 30),
    ("Arial.ttf", 27),
    ("Courier New.ttf", 26),
    ("Georgia.ttf", 24),
    ("Times New Roman.ttf", 23),
    ("Verdana.ttf", 22),
]

REAL_SCAN_TRUTHS: dict[str, tuple[str, int, str]] = {
    "med2": (
        "MEDRPT-2024-PAT-3847_medical_report_scan.pdf",
        1,
        """MEDRPT-2024-PAT-3847 - Jonathan M. Harrison
PHYSICAL EXAMINATION
General: Alert and oriented, no acute distress
HEENT: Normocephalic, pupils equal and reactive, no papilledema
Neck: Supple, no lymphadenopathy, no thyromegaly
Cardiovascular: Regular rate and rhythm, no murmurs or gallops
Respiratory: Clear to auscultation bilaterally, no wheezes or rales
Abdomen: Soft, non-tender, no organomegaly
Neurological: Cranial nerves II-XII intact, normal strength and sensation
Extremities: No edema, pulses 2+ bilaterally
LABORATORY RESULTS
Test Result Reference Range Flag
Glucose, Fasting 118 mg/dL 70-100 mg/dL HIGH
HbA1c 6.8% <5.7% HIGH
Total Cholesterol 215 mg/dL <200 mg/dL HIGH
LDL Cholesterol 142 mg/dL <100 mg/dL HIGH
HDL Cholesterol 48 mg/dL >40 mg/dL
Triglycerides 165 mg/dL <150 mg/dL HIGH
Creatinine 1.1 mg/dL 0.7-1.3 mg/dL
eGFR 82 mL/min >60 mL/min
TSH 2.4 mIU/L 0.4-4.0 mIU/L
Hemoglobin 14.2 g/dL 13.5-17.5 g/dL
WBC 7,200 /µL 4,500-11,000 /µL
Platelets 245,000 /µL 150,000-400,000 /µL
IMAGING STUDIES
CT Head without Contrast (10/28/2024):
FINDINGS: No acute intracranial hemorrhage, mass effect, or midline shift.
Normal gray-white matter differentiation. Ventricles and sulci are normal in
size and configuration. No abnormal extra-axial fluid collections. Paranasal
sinuses are clear. Mastoid air cells are well aerated.
IMPRESSION: Normal CT head examination. No acute intracranial pathology identified.
ASSESSMENT
1. Tension-type headaches - likely secondary to stress and poor sleep
2. Hypertension, Stage 1 - suboptimally controlled
3. Type 2 Diabetes Mellitus - fair control (HbA1c 6.8%)
4. Hyperlipidemia - LDL above target
Page 2 of 3""",
    ),
    "med3": (
        "MEDRPT-2024-PAT-3847_medical_report_scan.pdf",
        2,
        """MEDRPT-2024-PAT-3847 - Jonathan M. Harrison
TREATMENT PLAN
1. HEADACHE MANAGEMENT:
- Start Sumatriptan 50mg as needed for acute headache episodes
- Refer to Neurology for headache evaluation if symptoms persist
- Recommend stress management techniques and sleep hygiene
2. HYPERTENSION:
- Increase Lisinopril from 10mg to 20mg once daily
- Home blood pressure monitoring twice daily
- Target BP: <130/80 mmHg
- Dietary sodium restriction (<2300mg/day)
3. DIABETES MANAGEMENT:
- Continue Metformin 500mg twice daily
- Reinforce dietary modifications and exercise
- Target HbA1c: <7.0%
4. HYPERLIPIDEMIA:
- Start Atorvastatin 20mg once daily at bedtime
- Heart-healthy diet counseling
- Target LDL: <100 mg/dL
FOLLOW-UP APPOINTMENTS
Primary Care: 4 weeks for BP recheck and medication adjustment
Lab Work: Fasting lipid panel in 6 weeks after starting statin
Neurology Referral: If headaches do not improve in 2 weeks
Ophthalmology: Annual diabetic eye exam due
PATIENT EDUCATION PROVIDED
Discussed medication changes and potential side effects
Reviewed warning signs requiring immediate medical attention
Provided written instructions for home BP monitoring
Dietary counseling for DASH diet and low cholesterol
Stress reduction techniques and sleep hygiene handout
ATTENDING PHYSICIAN
Signature: Dr. Elizabeth Warren
Name: Elizabeth A. Warren, MD, FACP
License #: WA-MD-45782 Date: October 28, 2024
VERIFIED & APPROVED
Medical Records Department
Approval Code: MRD-2024-1028
CONFIDENTIALITY NOTICE: This medical record contains protected health information (PHI)
subject to HIPAA regulations. Unauthorized disclosure is prohibited by law. If you have
received this document in error, please notify the Medical Records Department immediately
at (206) 555-0100 and destroy all copies.
Page 3 of 3""",
    ),
    "report1": (
        "pdf_scanned_report.pdf",
        0,
        """# TECHNICAL REPORT
# Page 1
EXECUTIVE SUMMARY
This document presents the findings of our
technical analysis conducted in Q1 2024.
Key highlights include:
- System performance improvements
- Security enhancements
- User experience updates
The following pages detail our methodology
and recommendations.""",
    ),
    "invoice": (
        "pdf_scanned_invoice.pdf",
        0,
        """# INVOICE
Company: TechCorp Industries
Invoice Number: INV-2024-001
Date: January 15, 2024
BILL TO:
Acme Corporation
123 Main Street
New York, NY 10001
DESCRIPTION:
Software Development Services
Professional Consulting
Technical Support
TOTAL AMOUNT DUE: $5,000.00""",
    ),
    "minimal": (
        "pdf_scanned_minimal.pdf",
        0,
        """# NOTICE
This is a minimal test document
with just a few lines of text.
It should still be processed correctly.""",
    ),
}


def render_pdf_page(pdf_path: Path, page_index: int, dpi: int = DPI) -> Image.Image:
    """Render a PDF page to an 8-bit grayscale PIL image."""
    doc = pdfium.PdfDocument(str(pdf_path))
    return doc[page_index].render(scale=dpi / 72.0).to_pil().convert("L")


def degrade_poor(im: Image.Image, rng: np.random.Generator) -> Image.Image:
    """Simulate a ~120 DPI skewed, blurred, noisy, low-quality JPEG scan."""
    w, h = im.size
    rotated = im.rotate(
        float(rng.uniform(-1.2, 1.2)),
        fillcolor=255,
        resample=Image.BICUBIC,
    ).resize((int(w * 0.6), int(h * 0.6)), Image.BILINEAR)
    arr = np.asarray(rotated.filter(ImageFilter.GaussianBlur(0.6)), dtype=float)
    grad = np.linspace(0, 30, arr.shape[1])[None, :]
    arr = arr * 0.72 + 50.0 - grad + rng.normal(0, 9, arr.shape)
    buf = io.BytesIO()
    Image.fromarray(np.clip(arr, 0, 255).astype("uint8")).save(buf, "JPEG", quality=40)
    buf.seek(0)
    return Image.open(buf).convert("L")


def degrade_fax(im: Image.Image, rng: np.random.Generator) -> Image.Image:
    """Simulate a 1-bit thresholded fax with skew, noise, and salt-and-pepper."""
    rotated = im.rotate(
        float(rng.uniform(-0.6, 0.6)),
        fillcolor=255,
        resample=Image.BICUBIC,
    )
    arr = np.asarray(rotated.filter(ImageFilter.GaussianBlur(0.8)), dtype=float) + rng.normal(
        0, 22, (rotated.size[1], rotated.size[0])
    )
    binary = arr > 150
    salt = rng.random(binary.shape)
    binary = np.where(salt < 0.0015, False, np.where(salt > 0.9985, True, binary))
    return Image.fromarray((binary * 255).astype("uint8"))


def save_page(out_dir: Path, name: str, category: str, im: Image.Image, truth: str) -> None:
    """Write ``img/<cat>__<name>.png`` and ``truth/<cat>__<name>.txt``."""
    img_dir = out_dir / "img"
    truth_dir = out_dir / "truth"
    img_dir.mkdir(parents=True, exist_ok=True)
    truth_dir.mkdir(parents=True, exist_ok=True)
    im.save(img_dir / f"{category}__{name}.png")
    (truth_dir / f"{category}__{name}.txt").write_text(truth, encoding="utf-8")


def generate_all(
    out_dir: Path,
    repo_root: Path,
    markitdown_packages_dir: Path,
    fonts_dir: Path,
    seed: int = 7,
) -> int:
    """Generate all 53 synthetic/dev pages and return the count written."""
    rng = np.random.default_rng(seed)
    tf_dir = markitdown_packages_dir / "markitdown" / "tests" / "test_files"
    of_dir = markitdown_packages_dir / "markitdown-ocr" / "tests" / "ocr_test_data"

    pages: list[tuple[str, Image.Image, str]] = []
    for stem, indices in PDF_PAGES:
        pdf_path = tf_dir / f"{stem}.pdf"
        doc = pdfium.PdfDocument(str(pdf_path))
        for idx in indices:
            text = doc[idx].get_textpage().get_text_range()
            pages.append((f"doc_{stem[:12]}_{idx + 1}", render_pdf_page(pdf_path, idx), text))

    # Generated prose/number pages from repo docs across multiple typefaces.
    lines: list[str] = []
    for rel in REPO_DOC_FILES:
        doc_path = repo_root / rel
        if not doc_path.exists():
            continue
        for line in doc_path.read_text(encoding="utf-8").splitlines():
            s = line.strip()
            if re.match(r"^[A-Z][^|`<\[\]*]{60,}$", s) and s.isascii():
                lines.append(s)
    words = " ".join(lines).split()

    rd = random.Random(3)
    for k, (font_file, sz) in enumerate(FONT_SPECS):
        font_path = fonts_dir / font_file
        ft = ImageFont.truetype(str(font_path), sz)
        im = Image.new("L", (1654, 2339), 255)
        draw = ImageDraw.Draw(im)
        two_col = k >= 4
        cols = [(150, 700), (880, 700)] if two_col else [(170, 1310)]
        out_lines: list[str] = []
        for cx, cw in cols:
            y = 170
            j = rd.randrange(max(1, len(words) - 900))
            while y < 2120:
                ln = ""
                while True:
                    w = words[j % len(words)]
                    if rd.random() < 0.06:
                        w = rd.choice(
                            [
                                f"{rd.randrange(1000, 99999):,}",
                                f"${rd.randrange(10, 9999)}.{rd.randrange(10, 99)}",
                                f"{rd.randrange(1, 28):02d}/{rd.randrange(1, 12):02d}/20{rd.randrange(10, 26)}",
                                f"INV-{rd.randrange(1000, 9999)}",
                            ]
                        )
                    cand = f"{ln} {w}".strip()
                    if draw.textlength(cand, font=ft) > cw:
                        break
                    ln = cand
                    j += 1
                draw.text((cx, y), ln, font=ft, fill=15)
                out_lines.append(ln)
                y += int(sz * 1.42)
        suffix = "_2col" if two_col else ""
        pages.append((f"gen_{k + 1}{suffix}", im, "\n".join(out_lines)))

    for name, im, truth in pages:
        save_page(out_dir, name, "clean", im, truth)
        save_page(out_dir, name, "poor", degrade_poor(im, rng), truth)
        save_page(out_dir, name, "fax", degrade_fax(im, rng), truth)

    for name, (pdf_name, page_idx, truth) in REAL_SCAN_TRUTHS.items():
        base = tf_dir if "MEDRPT" in pdf_name else of_dir
        save_page(out_dir, name, "scan", render_pdf_page(base / pdf_name, page_idx), truth)

    blank = Image.new("L", (1654, 2339), 255)
    save_page(out_dir, "blank", "blank", blank, "")
    save_page(out_dir, "blank", "blankpoor", degrade_poor(blank, rng), "")
    save_page(out_dir, "blank", "blankfax", degrade_fax(blank, rng), "")

    return len(list((out_dir / "img").glob("*.png")))


def main(argv: list[str] | None = None) -> int:
    repo_default = Path(__file__).resolve().parents[2]
    parser = argparse.ArgumentParser(description="Generate the 53-page OCR benchmark dataset.")
    parser.add_argument("--out-dir", type=Path, required=True, help="Output directory (creates img/ and truth/).")
    parser.add_argument("--repo-root", type=Path, default=repo_default, help="Repository root containing docs/*.md.")
    parser.add_argument(
        "--markitdown-packages",
        type=Path,
        default=repo_default / "tmp" / "markitdown" / "packages",
        help="Path to markitdown packages/ directory containing sample PDFs.",
    )
    parser.add_argument(
        "--fonts-dir",
        type=Path,
        default=Path("/System/Library/Fonts/Supplemental"),
        help="Directory containing TrueType fonts.",
    )
    parser.add_argument("--seed", type=int, default=7, help="NumPy RNG seed for degradations.")
    args = parser.parse_args(argv)

    count = generate_all(
        out_dir=args.out_dir,
        repo_root=args.repo_root,
        markitdown_packages_dir=args.markitdown_packages,
        fonts_dir=args.fonts_dir,
        seed=args.seed,
    )
    print(f"Generated {count} pages in {args.out_dir}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
