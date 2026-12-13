# Test Fixtures Notice & Licenses

All files under `tests/fixtures/` are redistributable under the repository's
**MIT License** (see [LICENSE](../../LICENSE)).

- `people.csv`: original synthetic fixture included with `markitfast`.
- All other fixtures in subdirectories (`text/`, `csv/`, `json/`, `xml/`, `rss/`,
  `html/`, `docx/`, `pptx/`, `xlsx/`, `xls/`, `epub/`, `ipynb/`, `zip/`, `msg/`,
  `pdf/`, `image/`, `audio/`) are **100% synthetic, deterministic files** generated
  by [`benchmarks/generate_fixtures.py`](../../benchmarks/generate_fixtures.py).
- No proprietary or third-party upstream MarkItDown test files are committed here.
  For larger real-world benchmark documents, see [`benchmarks/corpus_manifest.json`](../../benchmarks/corpus_manifest.json)
  and [`benchmarks/fetch_corpus.py`](../../benchmarks/fetch_corpus.py). Those files are
  downloaded from their original sources when you run the benchmark and are never
  committed. Their licences vary: MIT (MarkItDown's test files), CC0/BSD, CC BY-SA
  (a Wikipedia excerpt), the IETF Trust's terms (RFC 8259), and arXiv's
  non-exclusive distribution licence, which permits downloading but not
  redistribution (two papers).

## Fixture Inventory

| Path | Format | Kind | Size (bytes) |
|---|---|---|---:|
| `audio/empty.wav` | audio | empty | 44 |
| `audio/malformed.wav` | audio | malformed | 17 |
| `audio/sample.wav` | audio | normal | 16158 |
| `csv/empty.csv` | csv | empty | 0 |
| `csv/malformed.csv` | csv | malformed | 36 |
| `csv/sample.csv` | csv | normal | 171 |
| `docx/empty.docx` | docx | empty | 925 |
| `docx/malformed.docx` | docx | malformed | 24 |
| `docx/sample.docx` | docx | normal | 2898 |
| `epub/empty.epub` | epub | empty | 680 |
| `epub/malformed.epub` | epub | malformed | 16 |
| `epub/sample.epub` | epub | normal | 1668 |
| `html/bing_serp.html` | bing_serp | normal | 329 |
| `html/empty.html` | html | empty | 0 |
| `html/malformed.html` | html | malformed | 58 |
| `html/sample.html` | html | normal | 1384 |
| `html/wikipedia.html` | wikipedia | normal | 588 |
| `html/youtube.html` | youtube | normal | 444 |
| `image/malformed.jpg` | image | malformed | 18 |
| `image/malformed.png` | image | malformed | 21 |
| `image/sample_exif.jpg` | image | normal | 3131 |
| `image/sample_meta.png` | image | normal | 441 |
| `ipynb/empty.ipynb` | ipynb | empty | 66 |
| `ipynb/malformed.ipynb` | ipynb | malformed | 40 |
| `ipynb/sample.ipynb` | ipynb | normal | 1248 |
| `json/empty.json` | json | empty | 0 |
| `json/malformed.json` | json | malformed | 18 |
| `json/sample.json` | json | normal | 213 |
| `msg/empty.msg` | msg | empty | 2560 |
| `msg/malformed.msg` | msg | malformed | 19 |
| `msg/sample.msg` | msg | normal | 3072 |
| `msg/sample_ansi.msg` | msg | normal | 3072 |
| `pdf/empty.pdf` | pdf | empty | 833 |
| `pdf/malformed.pdf` | pdf | malformed | 42 |
| `pdf/sample_bordered_table.pdf` | pdf | normal | 2316 |
| `pdf/sample_borderless_table.pdf` | pdf | normal | 2173 |
| `pdf/sample_mixed_prose_table.pdf` | pdf | normal | 3485 |
| `pdf/sample_multicolumn.pdf` | pdf | normal | 1757 |
| `pdf/sample_prose.pdf` | pdf | normal | 2197 |
| `pdf/sample_scanned_image.pdf` | pdf | edge | 58665 |
| `people.csv` | csv | normal | 36 |
| `pptx/empty.pptx` | pptx | empty | 27393 |
| `pptx/malformed.pptx` | pptx | malformed | 24 |
| `pptx/sample.pptx` | pptx | normal | 44984 |
| `rss/malformed.rss` | rss | malformed | 27 |
| `rss/sample_atom.xml` | atom | normal | 753 |
| `rss/sample_rss.xml` | rss | normal | 885 |
| `text/empty.txt` | text | empty | 0 |
| `text/sample.txt` | text | normal | 201 |
| `text/sample_utf16.txt` | text | normal | 84 |
| `xls/empty.xls` | xls | empty | 5632 |
| `xls/malformed.xls` | xls | malformed | 19 |
| `xls/sample.xls` | xls | normal | 5632 |
| `xlsx/empty.xlsx` | xlsx | empty | 4787 |
| `xlsx/malformed.xlsx` | xlsx | malformed | 16 |
| `xlsx/sample.xlsx` | xlsx | normal | 5540 |
| `xml/empty.xml` | xml | empty | 0 |
| `xml/malformed.xml` | xml | malformed | 35 |
| `xml/sample.xml` | xml | normal | 196 |
| `zip/empty.zip` | zip | empty | 22 |
| `zip/malformed.zip` | zip | malformed | 25 |
| `zip/nested_deep.zip` | zip | limit | 1694 |
| `zip/sample.zip` | zip | normal | 726 |
| `zip/zip_bomb_metadata.zip` | zip | limit | 2165 |
