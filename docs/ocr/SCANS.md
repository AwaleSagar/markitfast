# Proposed Public Scan Corpus for Built-in OCR Evaluation

> **Status: Pending project owner approval.**
> No scans have been downloaded. Per `PLAN.md` and `BRIEF.md`, downloading source files, extracting single pages, and producing hand-checked ground-truth text files are reserved for the project owner. All release gates that depend on real scans remain marked **pending** until this list is approved and populated.

## Purpose and Scope

This document proposes **50 openly licensed real scanned pages** for Phase 1–5 evaluation of markitfast's built-in OCR engine (`markitfast-ocr`, Indra Tiny). The corpus complements the 53 synthetic/rendered pages in `benchmarks/ocr/` by testing real-world scanner artefacts, multi-column layouts, tables, forms, 1-bit faxes, page rotations, blank pages, and five Latin-script languages.

- **Total proposed pages:** 50
- **Development split (`dev`):** 30 pages — used during Phases 1–4 for baseline measurement, stage comparison, and error analysis.
- **Sealed split (`sealed`):** 20 pages — **kept sealed until Phase 5** so tuning cannot overfit to them.
- **Receipts reporting rule:** Per `PLAN.md` (*Risks*), damaged/thermal receipts are a known weak area (25–34% word error rate); receipt pages (`S20`–`S22`) are **reported separately** from the main accuracy aggregate and documented as a known limit.
- **Blank pages rule:** Per `PLAN.md` (*Quality criteria for release*), blank and near-blank pages (`S47`–`S50`) must produce **no invented text**.
- **Licensing standard:** Every proposed source uses an unambiguous open licence or statutory public-domain status (U.S. Federal Government Public Domain under 17 U.S.C. § 105, CC0 1.0, CC-BY-4.0, Licence Ouverte 2.0, or statutory public-domain official texts). Non-commercial or licence-ambiguous academic datasets (such as FUNSD and RVL-CDIP) are explicitly excluded.

---

## Summary Tables

### Counts by Category and Split

| Category | Dev | Sealed | Total | Notes |
| --- | ---: | ---: | ---: | --- |
| Letters (`letter`) | 4 | 3 | 7 | Typed correspondence, letterheads, stamps, signatures |
| Forms (`form`) | 4 | 3 | 7 | Tax, customs, and administrative forms with boxes/checkboxes |
| Invoices (`invoice`) | 3 | 2 | 5 | Itemised commercial bills, currency formats, totals |
| Receipts (`receipt`) | 2 | 1 | 3 | Thermal/crinkled receipts; **reported separately** per `PLAN.md` |
| Two-column pages (`two-column`) | 4 | 3 | 7 | Official gazettes and technical reports; reading-order gate |
| Tables (`table`) | 4 | 3 | 7 | Bordered, borderless, and merged-header numeric tables |
| Faxes (`fax`) | 3 | 2 | 5 | 1-bit CCITT Group 3/4 fax scans, banners, speckle noise |
| Rotated / skewed (`rotated`) | 3 | 2 | 5 | 90°/180°/270° page turns and visible photocopy skew |
| Blank / near-blank (`blank`) | 3 | 1 | 4 | Blank versos, punch holes, bleed-through; must emit no text |
| **Total** | **30** | **20** | **50** | |

### Counts by Language and Split

All five languages are Latin-script, matching the first-release scope in `PLAN.md`, with balanced coverage in both splits.

| Language | Code | Dev | Sealed | Total | Key Diacritics / Script Features |
| --- | --- | ---: | ---: | ---: | --- |
| English | `en` | 13 | 9 | 22 | Baseline prose, numerals, dense tables, faxes, receipts |
| French | `fr` | 4 | 2 | 6 | `é è ê ë à â ç ô û œ « »`, non-breaking spaces before punctuation |
| German | `de` | 3 | 3 | 6 | `ä ö ü ß`, long compounds, European decimal/thousands (`1.234,50`) |
| Spanish | `es` | 4 | 2 | 6 | `á é í ó ú ü ñ ¿ ¡` |
| Italian | `it` | 3 | 3 | 6 | `à è é ì ò ù`, elisions (`l'`, `dell'`) |
| Blank / language-independent | `n/a` | 3 | 1 | 4 | No text expected |
| **Total** | | **30** | **20** | **50** | |

### Counts by Licence Family

| Licence | Pages | Sources |
| --- | ---: | --- |
| Public Domain — U.S. Federal Government (17 U.S.C. § 105) | 21 | NARA, Library of Congress, IRS, NASA NTRS, FRASER, U.S. Census, CIA FOIA, Internet Archive US Gov FOIA |
| CC-BY-4.0 (Creative Commons Attribution 4.0 International) | 12 | EUR-Lex / EU Publications Office (Decision 2011/833/EU), ICDAR 2019 SROIE, CORD v2 |
| Public Domain (`PD-old` / `PD-Italy` / `CC0 1.0`, verified per file) | 9 | Wikimedia Commons, Internet Archive PD |
| Public Domain — Statutory Official Texts (§ 5 UrhG / Art. 13 LPI / Art. 5 L. 633/1941) | 7 | OffeneGesetze.de (BGBl), BOE Gazeta Histórica, Gazzetta Ufficiale |
| Licence Ouverte / Etalab 2.0 (CC-BY-4.0 compatible) | 1 | Légifrance / JORF |
| **Total** | **50** | |

---

## Proposed Scan List (`S01`–`S50`)

> **Size estimates** reflect the single extracted page (typically 150–300 DPI PNG/JPEG/PDF page image) after download; multi-page source PDFs are larger before single-page extraction. Total corpus size after single-page extraction is approximately **15–25 MB**.

### 1. Letters (`S01`–`S07` — 4 dev, 3 sealed)

| ID | Split | Lang | Source Archive & URL | Exact Licence | Approx. Size / Pages | Why Included (Edge Case / Quality Aspect) |
| --- | --- | --- | --- | --- | --- | --- |
| `S01` | dev | `en` | National Archives (NARA) Catalog — typed federal correspondence (<https://catalog.archives.gov/>) | Public Domain (17 U.S.C. § 105) | 1 page (~300 KB) | Baseline typewritten business letter with letterhead, date, inside address, and uneven ribbon ink |
| `S02` | dev | `fr` | Wikimedia Commons — `Category:Letters (written messages)` French typed letter (<https://commons.wikimedia.org/wiki/Category:Letters_(written_messages)>) | Public Domain (`PD-old`) | 1 page (~350 KB) | French diacritics (`é, è, à, ç`) in typewritten prose with formal salutation and margin indents |
| `S03` | dev | `de` | Wikimedia Commons — `Category:Letterheads` German typed correspondence (<https://commons.wikimedia.org/wiki/Category:Letterheads>) | Public Domain (`PD-old`) | 1 page (~350 KB) | German umlauts (`ä, ö, ü`), `ß`, compound nouns, and multi-line letterhead metadata |
| `S04` | dev | `es` | EUR-Lex — Historical Official Journal Spanish formal notice/letter (<https://eur-lex.europa.eu/oj/direct-access.html>) | CC-BY-4.0 (EU Decision 2011/833/EU) | 1 page (~250 KB) | Spanish accents and `ñ` in formal institutional correspondence with numbered references |
| `S05` | sealed | `en` | National Archives (NARA) Catalog — typed agency memo with date stamp (<https://catalog.archives.gov/>) | Public Domain (17 U.S.C. § 105) | 1 page (~320 KB) | Tests robustness to overlaid rubber date stamp and handwritten signature block without corrupting nearby typed lines |
| `S06` | sealed | `it` | Wikimedia Commons — `Category:Letters (written messages)` Italian typed letter (<https://commons.wikimedia.org/wiki/Category:Letters_(written_messages)>) | Public Domain (`PD-Italy` / `PD-old`) | 1 page (~320 KB) | Italian elisions (`l'`, `dell'`), accented vowels, and archival paper yellowing |
| `S07` | sealed | `fr` | Légifrance — Historical *Journal officiel* (JORF) ministerial circular/letter (<https://www.legifrance.gouv.fr/jorf/jo>) | Licence Ouverte 2.0 (CC-BY-4.0 compatible) | 1 page (~280 KB) | French official circular with header reference codes, dates, and indented paragraphs |

### 2. Forms (`S08`–`S14` — 4 dev, 3 sealed)

| ID | Split | Lang | Source Archive & URL | Exact Licence | Approx. Size / Pages | Why Included (Edge Case / Quality Aspect) |
| --- | --- | --- | --- | --- | --- | --- |
| `S08` | dev | `en` | IRS Prior-Year Forms Archive — scanned 1990s Form 1040 (<https://www.irs.gov/pub/irs-prior/>) | Public Domain (17 U.S.C. § 105) | 1 page (~220 KB) | Dense multi-box government tax form with numbered lines, shaded boxes, and small-point instructions |
| `S09` | dev | `es` | IRS Prior-Year Forms Archive — scanned Spanish Form 1040-PR (<https://www.irs.gov/forms-instructions/prior-year>) | Public Domain (17 U.S.C. § 105) | 1 page (~220 KB) | Spanish-language structured form with accented field labels, checkboxes, and right-aligned numeric boxes |
| `S10` | dev | `fr` | EUR-Lex — Historical Official Journal French administrative annex form (<https://eur-lex.europa.eu/oj/direct-access.html>) | CC-BY-4.0 (EU Decision 2011/833/EU) | 1 page (~260 KB) | Boxed French customs/administrative form testing field-label reading order inside grid cells |
| `S11` | dev | `it` | EUR-Lex — Historical Official Journal Italian administrative annex form (<https://eur-lex.europa.eu/oj/direct-access.html>) | CC-BY-4.0 (EU Decision 2011/833/EU) | 1 page (~260 KB) | Italian structured form with numbered boxes, dotted fill lines, and footnote markers |
| `S12` | sealed | `en` | IRS Prior-Year Forms Archive — scanned 1990s Form 941 (<https://www.irs.gov/pub/irs-prior/>) | Public Domain (17 U.S.C. § 105) | 1 page (~210 KB) | Quarterly employer tax form with checkboxes, multi-part entry rows, and fine horizontal rules |
| `S13` | sealed | `de` | EUR-Lex — Historical Official Journal German administrative annex form (<https://eur-lex.europa.eu/oj/direct-access.html>) | CC-BY-4.0 (EU Decision 2011/833/EU) | 1 page (~260 KB) | Dense German compound field labels in tight form boxes (tests line-crop truncation and wrapping) |
| `S14` | sealed | `es` | BOE — Gazeta Histórica Spanish official declaration form annex (<https://www.boe.es/buscar/gazeta.php>) | Public Domain (Spanish Art. 13 LPI) | 1 page (~280 KB) | Archival Spanish administrative form with heavy ruled boxes and mixed bold/condensed typography |

### 3. Invoices (`S15`–`S19` — 3 dev, 2 sealed)

| ID | Split | Lang | Source Archive & URL | Exact Licence | Approx. Size / Pages | Why Included (Edge Case / Quality Aspect) |
| --- | --- | --- | --- | --- | --- | --- |
| `S15` | dev | `en` | Wikimedia Commons — `Category:Invoices` English commercial invoice (<https://commons.wikimedia.org/wiki/Category:Invoices>) | Public Domain (`PD-old` / `CC0 1.0`) | 1 page (~400 KB) | Classic itemised invoice testing numeric accuracy on quantities, unit prices, subtotals, and currency symbols |
| `S16` | dev | `de` | Wikimedia Commons — `Category:Invoices` German *Rechnung* (<https://commons.wikimedia.org/wiki/Category:Invoices>) | Public Domain (`PD-old`) | 1 page (~380 KB) | German invoice with European numeric punctuation (`1.234,50`), tax lines, and multi-line vendor header |
| `S17` | dev | `it` | Wikimedia Commons — `Category:Invoices` Italian *Fattura* (<https://commons.wikimedia.org/wiki/Category:Invoices>) | Public Domain (`PD-Italy` / `PD-old`) | 1 page (~380 KB) | Italian itemised bill with tabular columns, postal/tax IDs, and aged paper contrast |
| `S18` | sealed | `en` | Wikimedia Commons — `Category:Invoices, bills and receipts` stamped invoice (<https://commons.wikimedia.org/wiki/Category:Invoices,_bills_and_receipts>) | Public Domain (`PD-old` / `CC0 1.0`) | 1 page (~420 KB) | Invoice with diagonal "PAID" stamp crossing line items — tests OCR resilience to overlapping ink |
| `S19` | sealed | `fr` | Wikimedia Commons — `Category:Invoices` French *Facture* (<https://commons.wikimedia.org/wiki/Category:Invoices>) | Public Domain (`PD-old`) | 1 page (~380 KB) | French commercial invoice with accented item descriptions, totals, and ornamental header |

### 4. Receipts — Reported Separately (`S20`–`S22` — 2 dev, 1 sealed)

> Per `PLAN.md`, receipts remain a known hard case (25–34% word error on damaged thermal paper) and are scored and reported separately from the main release gate.

| ID | Split | Lang | Source Archive & URL | Exact Licence | Approx. Size / Pages | Why Included (Edge Case / Quality Aspect) |
| --- | --- | --- | --- | --- | --- | --- |
| `S20` | dev | `en` | ICDAR 2019 SROIE Dataset — thermal retail receipt (<https://rrc.cvc.uab.es/?ch=13>) | CC-BY-4.0 | 1 page (~180 KB) | Narrow thermal-paper receipt with low-contrast dot-matrix/thermal font and right-aligned prices |
| `S21` | dev | `en` | CORD v2 (Consolidated Receipt Dataset) — retail receipt (<https://github.com/clovaai/cord>) | CC-BY-4.0 | 1 page (~200 KB) | Slightly crinkled receipt testing uneven lighting, small item codes, and tax/total numeric accuracy |
| `S22` | sealed | `en` | ICDAR 2019 SROIE Dataset — faded/creased receipt (<https://rrc.cvc.uab.es/?ch=13>) | CC-BY-4.0 | 1 page (~180 KB) | Sealed stress test for faded ink, horizontal fold crease, and slight baseline skew on thermal paper |

### 5. Two-Column Pages (`S23`–`S29` — 4 dev, 3 sealed)

| ID | Split | Lang | Source Archive & URL | Exact Licence | Approx. Size / Pages | Why Included (Edge Case / Quality Aspect) |
| --- | --- | --- | --- | --- | --- | --- |
| `S23` | dev | `en` | Library of Congress — *Federal Register* scanned issue (<https://www.loc.gov/collections/federal-register/>) | Public Domain (17 U.S.C. § 105) | 1 page (~350 KB) | Dense multi-column U.S. legal gazette with narrow column gutters and running headers (tests reading order) |
| `S24` | dev | `fr` | EUR-Lex — Historical Official Journal French two-column page (<https://eur-lex.europa.eu/oj/direct-access.html>) | CC-BY-4.0 (EU Decision 2011/833/EU) | 1 page (~280 KB) | Two-column French regulation with numbered articles and footnote blocks across columns |
| `S25` | dev | `de` | OffeneGesetze.de — *Bundesgesetzblatt* (BGBl) scanned issue (<https://offenegesetze.de/>) | Public Domain (German § 5 UrhG) | 1 page (~300 KB) | German two-column federal statute page with section symbols (`§`), hyphenated compounds, and page headers |
| `S26` | dev | `es` | BOE — Gazeta Histórica Spanish two-column official gazette (<https://www.boe.es/buscar/gazeta.php>) | Public Domain (Spanish Art. 13 LPI) | 1 page (~320 KB) | Spanish two-column official decree with tight column spacing and drop-cap/bold section titles |
| `S27` | sealed | `en` | NASA Technical Reports Server (NTRS) — two-column technical report (<https://ntrs.nasa.gov/citations/19660013057>) | Public Domain (17 U.S.C. § 105) | 1 page (~340 KB) | Scanned 1960s two-column aerospace report with headings, inline references, and figure captions |
| `S28` | sealed | `it` | *Gazzetta Ufficiale della Repubblica Italiana* — historical archive (<https://www.gazzettaufficiale.it/>) | Public Domain (Italian Law No. 633/1941 Art. 5) | 1 page (~300 KB) | Italian two-column official gazette testing column-break detection and accented legal prose |
| `S29` | sealed | `de` | EUR-Lex — Historical Official Journal German two-column regulation (<https://eur-lex.europa.eu/oj/direct-access.html>) | CC-BY-4.0 (EU Decision 2011/833/EU) | 1 page (~280 KB) | Sealed German two-column legislative text with spanning title and bottom footnotes |

### 6. Tables (`S30`–`S36` — 4 dev, 3 sealed)

| ID | Split | Lang | Source Archive & URL | Exact Licence | Approx. Size / Pages | Why Included (Edge Case / Quality Aspect) |
| --- | --- | --- | --- | --- | --- | --- |
| `S30` | dev | `en` | U.S. Census Bureau — *Statistical Abstract of the United States* historical scan (<https://www.census.gov/library/publications/time-series/statistical_abstracts.html>) | Public Domain (17 U.S.C. § 105) | 1 page (~350 KB) | Dense numeric census table with multi-level merged column headers and thousands separators |
| `S31` | dev | `en` | FRASER (Federal Reserve Archival System) — historical statistical/balance-sheet table (<https://fraser.stlouisfed.org/>) | Public Domain (17 U.S.C. § 105) | 1 page (~320 KB) | Borderless financial table (horizontal rules only, no vertical gridlines) — tests whitespace column splitting |
| `S32` | dev | `fr` | EUR-Lex — Historical Official Journal French customs tariff table (<https://eur-lex.europa.eu/oj/direct-access.html>) | CC-BY-4.0 (EU Decision 2011/833/EU) | 1 page (~290 KB) | Gridlined table with multi-line cell descriptions and merged category rows (tests HTML fallback for merged cells) |
| `S33` | dev | `it` | EUR-Lex — Historical Official Journal Italian budget/statistical annex table (<https://eur-lex.europa.eu/oj/direct-access.html>) | CC-BY-4.0 (EU Decision 2011/833/EU) | 1 page (~290 KB) | Italian multi-column numeric table with footnote superscripts inside cells |
| `S34` | sealed | `en` | NASA Technical Reports Server (NTRS) — engineering measurement table (<https://ntrs.nasa.gov/>) | Public Domain (17 U.S.C. § 105) | 1 page (~300 KB) | Scientific table with negative numbers, decimals, units, and tight row spacing |
| `S35` | sealed | `de` | OffeneGesetze.de — *Bundesgesetzblatt* statutory fee/tariff schedule table (<https://offenegesetze.de/>) | Public Domain (German § 5 UrhG) | 1 page (~310 KB) | German ruled legal schedule with European decimal commas and multi-row spans |
| `S36` | sealed | `es` | EUR-Lex — Historical Official Journal Spanish tariff/agricultural annex table (<https://eur-lex.europa.eu/oj/direct-access.html>) | CC-BY-4.0 (EU Decision 2011/833/EU) | 1 page (~290 KB) | Spanish multi-column numeric annex table testing table-structure verification and pipe-table formatting |

### 7. Faxes (`S37`–`S41` — 3 dev, 2 sealed)

| ID | Split | Lang | Source Archive & URL | Exact Licence | Approx. Size / Pages | Why Included (Edge Case / Quality Aspect) |
| --- | --- | --- | --- | --- | --- | --- |
| `S37` | dev | `en` | CIA FOIA Electronic Reading Room — declassified faxed memorandum (<https://www.cia.gov/readingroom/>) | Public Domain (17 U.S.C. § 105) | 1 page (~120 KB) | 1-bit CCITT fax scan with top transmission header (`FROM/TO/DATE/PAGE`), broken strokes, and salt-and-pepper noise |
| `S38` | dev | `en` | National Archives (NARA) Catalog — scanned fax cover sheet and memo (<https://catalog.archives.gov/>) | Public Domain (17 U.S.C. § 105) | 1 page (~150 KB) | 200 DPI monochrome fax transmission with mixed bold headers, ruled fields, and light speckle |
| `S39` | dev | `en` | Internet Archive — U.S. Government FOIA/FCC docket faxed filing (<https://archive.org/details/governmentpublications>) | Public Domain (17 U.S.C. § 105) | 1 page (~140 KB) | CCITT Group 4 1-bit faxed regulatory filing testing our `fax` crate decoder path and low-res binarized text |
| `S40` | sealed | `en` | CIA FOIA Electronic Reading Room — degraded multi-generation faxed cable (<https://www.cia.gov/readingroom/>) | Public Domain (17 U.S.C. § 105) | 1 page (~130 KB) | Heavy binarization degradation and thick/thin character erosion (stress-tests line recognition vs Tesseract) |
| `S41` | sealed | `en` | National Archives (NARA) Catalog — faxed federal agency correspondence (<https://catalog.archives.gov/>) | Public Domain (17 U.S.C. § 105) | 1 page (~140 KB) | Sealed 1-bit fax with timestamp banner and slight feed skew |

### 8. Rotated and Skewed Pages (`S42`–`S46` — 3 dev, 2 sealed)

| ID | Split | Lang | Source Archive & URL | Exact Licence | Approx. Size / Pages | Why Included (Edge Case / Quality Aspect) |
| --- | --- | --- | --- | --- | --- | --- |
| `S42` | dev | `en` | NASA Technical Reports Server (NTRS) — landscape table scanned 90° clockwise (<https://ntrs.nasa.gov/>) | Public Domain (17 U.S.C. § 105) | 1 page (~320 KB) | Landscape page stored upright (90° CW rotation) — tests `orient.onnx` 90° turn detection before table extraction |
| `S43` | dev | `en` | National Archives (NARA) Catalog — archival memo scanned 180° upside down (<https://catalog.archives.gov/>) | Public Domain (17 U.S.C. § 105) | 1 page (~280 KB) | Upside-down (180°) scan — tests `orient.onnx` 180° flip detection and recovery |
| `S44` | dev | `es` | BOE — Gazeta Histórica landscape table/decree scanned 270° (<https://www.boe.es/buscar/gazeta.php>) | Public Domain (Spanish Art. 13 LPI) | 1 page (~310 KB) | 270° (90° CCW) rotated Spanish page — tests non-English orientation detection |
| `S45` | sealed | `en` | FRASER (Federal Reserve Archival System) — landscape statistical table scanned 90° (<https://fraser.stlouisfed.org/>) | Public Domain (17 U.S.C. § 105) | 1 page (~330 KB) | Sealed 90°-rotated dense numeric table testing end-to-end rotation + table recovery |
| `S46` | sealed | `it` | *Gazzetta Ufficiale* historical archive — skewed photocopy (~4°–6° tilt) (<https://www.gazzettaufficiale.it/>) | Public Domain (Italian Law No. 633/1941 Art. 5) | 1 page (~300 KB) | Visible deskew test (~4°–6° tilt + dark book-gutter shadow) — tests `estimate_skew` and `upright` in `orient.rs` |

### 9. Blank and Near-Blank Pages (`S47`–`S50` — 3 dev, 1 sealed)

> Per `PLAN.md`, blank pages must produce **zero invented text**.

| ID | Split | Lang | Source Archive & URL | Exact Licence | Approx. Size / Pages | Why Included (Edge Case / Quality Aspect) |
| --- | --- | --- | --- | --- | --- | --- |
| `S47` | dev | `n/a` | NASA Technical Reports Server (NTRS) — blank scanned verso page (<https://ntrs.nasa.gov/>) | Public Domain (17 U.S.C. § 105) | 1 page (~90 KB) | Clean blank scanned page with subtle paper grain; must output empty Markdown |
| `S48` | dev | `n/a` | National Archives (NARA) Catalog — blank separator sheet with punch holes & edge shadow (<https://catalog.archives.gov/>) | Public Domain (17 U.S.C. § 105) | 1 page (~110 KB) | Non-text visual artefacts (binder holes, dark scanner edge) that frequently trigger OCR hallucinations |
| `S49` | dev | `n/a` | Internet Archive — Public Domain book blank endpaper with faint show-through (<https://archive.org/details/texts>) | Public Domain (`PD-old`) | 1 page (~150 KB) | Faint reverse-side bleed-through on aged paper — tests false-positive suppression in `det.onnx` |
| `S50` | sealed | `n/a` | NASA Technical Reports Server (NTRS) — blank backing page with light dust/speckle (<https://ntrs.nasa.gov/>) | Public Domain (17 U.S.C. § 105) | 1 page (~95 KB) | Sealed blank-page regression check for zero hallucinated characters |

---

## Datasets Considered and Excluded

To keep redistribution and commercial-use rights unambiguous for markitfast, the following well-known OCR datasets were reviewed and **excluded**:

| Dataset | Reason for Exclusion |
| --- | --- |
| **FUNSD** (Form Understanding in Noisy Scanned Documents) | Restricted by EPFL-LTS5 terms to **non-commercial, research, and educational use only**; derived from RVL-CDIP. |
| **RVL-CDIP** | Derived from the Legacy Tobacco Document Library (IIT-CDIP); carries non-commercial/archival restrictions rather than an unambiguous open licence. |
| **Gallica (BnF) digital reproductions** | While underlying works are public domain, BnF's reuse terms impose separate commercial-reuse licensing/fees on Gallica's digital scans; excluded in favour of EUR-Lex (CC-BY-4.0) and Légifrance (Licence Ouverte 2.0). |

---

## Owner Approval and Next Steps

1. **Review & approve:** Project owner reviews the 50 proposed entries, sources, licences, and the 30/20 split above.
2. **Download & pin provenance:** Once approved, the project owner downloads each selected document, extracts the single target page into a local (uncommitted or private) directory, and records the exact item URL, page number, and SHA-256 hash in the local scan manifest.
3. **Verify per-file licence tags:** For multi-item archives (Wikimedia Commons, Internet Archive), confirm the individual file page carries the exact `PD-old` / `PD-USGov` / `PD-Italy` / `CC0 1.0` / `CC-BY-4.0` tag before keeping it.
4. **Hand-check ground truth:** Transcribe and hand-check the reference text for all 50 pages.
5. **Keep sealed split isolated:** Store `S05`–`S07`, `S12`–`S14`, `S18`–`S19`, `S22`, `S27`–`S29`, `S34`–`S36`, `S40`–`S41`, `S45`–`S46`, and `S50` (20 pages) sealed until Phase 5 release-gate evaluation.
