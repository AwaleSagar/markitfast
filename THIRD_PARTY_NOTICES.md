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
