# Third-party notices

markitfast is an independent Rust reimplementation of
[Microsoft MarkItDown](https://github.com/microsoft/markitdown). It is not
affiliated with or endorsed by Microsoft.

## Microsoft MarkItDown

Parts of markitfast are adapted from MarkItDown
[v0.1.10](https://github.com/microsoft/markitdown/tree/06dd724d5ea980f03a25de87a02f5d25c68addd3)
(commit `06dd724`):

- **Python package:** files under
  [`crates/markitfast-py/python/markitfast/`](crates/markitfast-py/python/markitfast/)
  that start with an "Adapted from Microsoft MarkItDown" header. They keep
  MarkItDown's public API so existing code can switch with one import.
- **Compatibility tests:** the upstream test suite under
  [`tests/upstream/markitdown/`](tests/upstream/markitdown/), unchanged.

The Rust core reimplements MarkItDown's documented behavior and output format.

MarkItDown is distributed under the MIT license.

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
SOFTWARE
```

## Datalab Indra Tiny

The built-in OCR engine in [`crates/markitfast-ocr/`](crates/markitfast-ocr/)
embeds converted ONNX weights from
[Datalab Indra Tiny](https://huggingface.co/datalab-to/indra-tiny)
(revision `3ad0f39b22b21028792139f257a80986b51ea51b`) and ports pre/post-processing
logic from [`indra-ocr`](https://github.com/datalab-to/indra) (v1.3.1):

- **Model weights and metadata:** files under
  [`crates/markitfast-ocr/weights/`](crates/markitfast-ocr/weights/), converted
  from Indra Tiny for RTen 0.24.0 compatibility (blockwise dequantization
  folding and INT4/FLOAT16 widening) with SHA-256 digests recorded in
  [`SHA256SUMS.txt`](crates/markitfast-ocr/weights/SHA256SUMS.txt).
- **Ported Rust modules:** files under
  [`crates/markitfast-ocr/src/`](crates/markitfast-ocr/src/) that carry an
  Apache-2.0 notice.

Indra Tiny and `indra-ocr` are distributed by Datalab under the Apache License,
Version 2.0.

```text
Apache License
Version 2.0, January 2004
http://www.apache.org/licenses/

Copyright (c) Datalab

Licensed under the Apache License, Version 2.0 (the "License");
you may not use this file except in compliance with the License.
You may obtain a copy of the License at

    http://www.apache.org/licenses/LICENSE-2.0

Unless required by applicable law or agreed to in writing, software
distributed under the License is distributed on an "AS IS" BASIS,
WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
See the License for the specific language governing permissions and
limitations under the License.
```
