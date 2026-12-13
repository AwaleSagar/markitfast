# Fuzzing markitfast

Run these commands from the repository root using stable Rust and cargo-fuzz.
The separate workspace keeps libFuzzer out of normal builds. The seed script
copies the fixture manifest inputs to disposable directories. The first byte
of each conversion input selects an extension from [formats.txt](formats.txt).
Append new extensions to preserve the meaning of saved inputs.

```sh
cargo install cargo-fuzz --locked
python3 fuzz/seed.py
for name in detect convert; do
  cargo fuzz run --sanitizer none --target-dir "$PWD/target/fuzz" \
    "$name" "tmp/fuzz/$name" -- -runs=50000 -timeout=8 -rss_limit_mb=1024 \
    -max_len=65536 -artifact_prefix="$PWD/tmp/fuzz/" || exit 1
done
```

The detection target checks the first guess against single-format detection.
The conversion target exercises the registry with input, archive, PDF and
time limits. A rejected document is expected. Crashes, hangs, and assertion
failures need investigation. Reproduce them by passing the artifact path in
place of the corpus directory. Add a minimized regression test to the core
crate before fixing the problem. These smoke runs use coverage instrumentation
without a memory sanitizer.
