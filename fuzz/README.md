# Fuzzing markitfast

Run these commands from the repository root using stable Rust and cargo-fuzz.
The separate workspace keeps libFuzzer out of normal builds. The seed script
copies the fixture manifest inputs to disposable directories. The first byte
of each conversion input selects an extension from [formats.txt](formats.txt).
Append new extensions to preserve the meaning of saved inputs.

```sh
cargo install cargo-fuzz --locked
python3 fuzz/seed.py
for name in detect convert ocr_decode ocr_engine; do
  cargo fuzz run --release --sanitizer none --target-dir "$PWD/target/fuzz" \
    "$name" "tmp/fuzz/$name" -- -runs=50000 -timeout=8 -rss_limit_mb=1024 \
    -max_len=65536 -artifact_prefix="$PWD/tmp/fuzz/" || exit 1
done
```

The detection target checks the first guess against single-format detection.
The conversion target exercises the registry with input, archive, PDF and
time limits. `ocr_decode` feeds hostile JPEG, fax and raw samples to the OCR image
decoders, and `ocr_engine` runs the whole OCR engine on small arbitrary pages; it
is much slower, so use `-max_total_time=3600` instead of a run count for long
campaigns. A rejected document is expected. Crashes, hangs, and assertion
failures need investigation. Reproduce them by passing the artifact path in
place of the corpus directory. Add a minimized regression test to the core
crate before fixing the problem. These smoke runs use coverage instrumentation
without a memory sanitizer.

On macOS, set `RUSTFLAGS="-Clink-arg=-Wl,-undefined,dynamic_lookup"`: RTen also
builds a dynamic library, which does not link with coverage instrumentation
otherwise.
