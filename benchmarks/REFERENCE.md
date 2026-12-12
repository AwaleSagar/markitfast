# Microsoft MarkItDown reference

The [benchmarks](README.md) and [compatibility specification](../docs/COMPATIBILITY_SPEC.md)
use the same upstream release.

## Pinned release

| Field | Value |
|---|---|
| Upstream repository | [microsoft/markitdown](https://github.com/microsoft/markitdown/tree/v0.1.10) |
| Pinned PyPI package | `markitdown[all]==0.1.10` |
| Pinned git tag | `v0.1.10` |
| Pinned git commit SHA | `06dd724d5ea980f03a25de87a02f5d25c68addd3` |
| Reference Python runtime | CPython `3.12.14` (macOS arm64) |
| Reference venv path (outside repo) | `/tmp/markitfast-ref-venv` |
| Upstream clone path (outside repo) | `/tmp/markitfast-upstream-markitdown` |

To install the reference and check out the pinned commit, run the following
from the repository root.

```sh
./benchmarks/setup_reference.sh
```

The script uses `uv` with Python 3.12 when available. Otherwise it uses
`python3` and pip. It verifies the Git commit and pins the MarkItDown package
version. Transitive dependencies can change between installs. Compare the
installed versions with the snapshot below when investigating a discrepancy.

The benchmark checkout and corpus downloads stay outside the repository.
The [fixture notice](../tests/fixtures/NOTICE.md) covers the synthetic inputs.

## Reference dependency snapshot

Installed via `uv pip install "markitdown[all]==0.1.10"` on CPython 3.12.14:

```text
azure-ai-contentunderstanding==1.2.0b3
azure-ai-documentintelligence==1.0.2
azure-core==1.41.0
azure-identity==1.27.1
beautifulsoup4==4.15.0
certifi==2026.11.20
cffi==2.1.1
charset-normalizer==3.5.3
click==8.5.1
cobble==0.1.4
cryptography==51.0.1
defusedxml==0.7.1
et-xmlfile==2.0.0
flatbuffers==25.12.19
idna==3.22
isodate==0.7.2
lxml==6.2.1
magika==1.0.3
mammoth==1.13.1
markdownify==1.2.4
markitdown==0.1.10
msal==1.40.0
msal-extensions==1.3.1
numpy==2.5.5
olefile==0.47
onnxruntime==1.32.0
openpyxl==3.1.5
packaging==26.4
pandas==3.1.2
pdfminer-six==20260107
pdfplumber==0.11.11
pillow==13.0.0
protobuf==7.37.0
pycparser==3.12
pydub==0.25.1
pyjwt==2.15.1
pypdfium2==5.15.2
python-dateutil==4.0.0
python-pptx==1.0.2
requests==2.34.2
soupsieve==4.1.4
speechrecognition==3.18.0
typing-extensions==4.16.0
tzdata==2026.6
urllib3==2.8.0
xlrd==2.0.2
xlsxwriter==3.3.5
youtube-transcript-api==1.2.6
```

## Optional External Tools & Competitor Availability

During baseline capture on this machine:

| Tool | Status |
|---|---|
| `exiftool` | Not installed (upstream `ImageConverter` / `AudioConverter` return empty metadata without `exiftool`) |
| `ffmpeg` | Not installed (`pydub` cannot transcode MP3/M4A without `ffmpeg`; WAV is read natively) |
| `pandoc` | Not installed |
| `anydoc` | Not installed |
| `docling` | Not installed |

## Upstream License Notice

`markitfast` is an independent project and is not affiliated with or endorsed by Microsoft.
The compatibility specification (`docs/COMPATIBILITY_SPEC.md`) and golden reference outputs
(`benchmarks/golden/`) were derived from inspecting and executing Microsoft MarkItDown
`v0.1.10`, which is distributed under the MIT License:

```text
MIT License

Copyright (c) Microsoft Corporation.

Permission is hereby granted, free of charge, to any person obtaining a copy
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
SOFTWARE.
```
