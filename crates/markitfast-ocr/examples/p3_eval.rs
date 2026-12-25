//! Phase 3 end-to-end (`Engine::recognize_gray`) evaluator producing JSON
//! compatible with `benchmarks/ocr/score.py`.
//!
//! Runs the complete 7-stage pure-Rust OCR pipeline (orient -> detect ->
//! recognize -> layout -> tables + verify -> markdown) on raw page images
//! with no `--stage-ref` shortcuts.
//!
//! Usage:
//! ```sh
//! cargo run --release -p markitfast-ocr --example p3_eval -- \
//!     --threads 4 \
//!     --out /tmp/p3_eval.json
//! ```

use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::time::Instant;

use markitfast_ocr::engine::{Engine, Options};
use markitfast_ocr::raster::Gray;
use serde_json::{Value, json};

type DynError = Box<dyn std::error::Error>;

struct Args {
    img_dir: PathBuf,
    threads: usize,
    out: PathBuf,
    engine: String,
    furniture: bool,
    tables: bool,
    orient: bool,
}

fn parse_args() -> Result<Args, DynError> {
    let mut img_dir = PathBuf::from("tmp/ocr-ref/pages/img");
    let mut threads = 4usize;
    let mut out = PathBuf::from("/tmp/p3_eval.json");
    let mut engine = "markitfast_p3".to_string();
    let mut furniture = true;
    let mut tables = true;
    let mut orient = true;

    let mut it = env::args().skip(1);
    while let Some(flag) = it.next() {
        match flag.as_str() {
            "--img-dir" => {
                img_dir = PathBuf::from(it.next().ok_or("missing value for --img-dir")?);
            }
            "--threads" => {
                let raw = it.next().ok_or("missing value for --threads")?;
                threads = raw.parse()?;
            }
            "--out" => {
                out = PathBuf::from(it.next().ok_or("missing value for --out")?);
            }
            "--engine" => {
                engine = it.next().ok_or("missing value for --engine")?;
            }
            "--no-furniture" => {
                furniture = false;
            }
            "--no-tables" => {
                tables = false;
            }
            "--no-orient" => {
                orient = false;
            }
            other => {
                return Err(format!("unknown argument: {other}").into());
            }
        }
    }

    Ok(Args {
        img_dir,
        threads,
        out,
        engine,
        furniture,
        tables,
        orient,
    })
}

fn load_pngs_gray(paths: &[PathBuf]) -> Result<HashMap<PathBuf, Gray>, DynError> {
    let venv_py = PathBuf::from("tmp/ocr-ref/indra/venv/bin/python");
    let python = if venv_py.exists() {
        venv_py
    } else {
        PathBuf::from("python3")
    };

    let script = r#"
import struct, sys, cv2
out = sys.stdout.buffer
for p in sys.argv[1:]:
    img = cv2.imread(p, cv2.IMREAD_GRAYSCALE)
    if img is None:
        raise RuntimeError(f"failed to read {p}")
    h, w = img.shape[:2]
    out.write(struct.pack("<II", w, h))
    out.write(img.tobytes())
out.flush()
"#;

    let output = Command::new(&python)
        .arg("-c")
        .arg(script)
        .args(paths)
        .output()?;
    if !output.status.success() {
        return Err(format!(
            "python PNG decode failed: {}",
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }

    let buf = output.stdout;
    let mut pos = 0usize;
    let mut map = HashMap::with_capacity(paths.len());
    for path in paths {
        let hdr = buf.get(pos..pos + 8).ok_or("truncated PNG decode header")?;
        let w_bytes: [u8; 4] = hdr.get(0..4).ok_or("missing width bytes")?.try_into()?;
        let h_bytes: [u8; 4] = hdr.get(4..8).ok_or("missing height bytes")?.try_into()?;
        let w = usize::try_from(u32::from_le_bytes(w_bytes))?;
        let h = usize::try_from(u32::from_le_bytes(h_bytes))?;
        pos += 8;

        let nbytes = w.checked_mul(h).ok_or("image pixel count overflow")?;
        let pixels = buf
            .get(pos..pos + nbytes)
            .ok_or("truncated PNG pixel payload")?;
        pos += nbytes;

        let gray = Gray::new(w, h, pixels.to_vec())?;
        map.insert(path.clone(), gray);
    }
    Ok(map)
}

/// Read current resident set size (KiB) via `ps -o rss= -p <pid>` (no `unsafe`).
fn current_rss_kb() -> Option<u64> {
    let pid = std::process::id().to_string();
    let out = Command::new("ps")
        .args(["-o", "rss=", "-p", &pid])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8_lossy(&out.stdout).trim().parse().ok()
}

fn main() -> Result<(), DynError> {
    let args = parse_args()?;

    let mut pngs: Vec<PathBuf> = fs::read_dir(&args.img_dir)?
        .filter_map(|e| e.ok().map(|entry| entry.path()))
        .filter(|p| p.extension().is_some_and(|ext| ext == "png"))
        .collect();
    pngs.sort();
    if pngs.is_empty() {
        return Err(format!("no .png files found in {}", args.img_dir.display()).into());
    }

    let images = load_pngs_gray(&pngs)?;

    let t_load = Instant::now();
    let engine = Engine::new(Options {
        threads: Some(args.threads),
        furniture: args.furniture,
        tables: args.tables,
        orient: args.orient,
        ..Options::default()
    })?;
    let load_ms = t_load.elapsed().as_secs_f64() * 1e3;

    let mut pages = Vec::with_capacity(pngs.len());
    let mut times_ms = Vec::with_capacity(pngs.len());
    let mut max_rss_kb: u64 = current_rss_kb().unwrap_or(0);

    for img_path in &pngs {
        let page_id = img_path
            .file_stem()
            .and_then(|s| s.to_str())
            .ok_or("non-UTF-8 image filename")?
            .to_string();
        let raw_gray = images
            .get(img_path)
            .ok_or_else(|| format!("missing decoded image for {page_id}"))?;

        let t0 = Instant::now();
        let page = engine.recognize_gray(raw_gray, None)?;
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1e3;
        times_ms.push(elapsed_ms);

        if let Some(rss) = current_rss_kb()
            && rss > max_rss_kb
        {
            max_rss_kb = rss;
        }

        pages.push(json!({
            "img": img_path.display().to_string(),
            "page_id": page_id,
            "ms": [elapsed_ms],
            "markup": page.markdown,
            "turn": page.turn,
            "skew": page.skew,
            "tables": page.tables.len(),
            "err": Value::Null,
        }));
    }

    let max_rss_bytes = max_rss_kb.saturating_mul(1024);
    let payload = json!({
        "engine": args.engine,
        "threads": args.threads,
        "iters": 1,
        "load_ms": load_ms,
        "max_rss_kb": max_rss_kb,
        "max_rss_bytes": max_rss_bytes,
        "pages": pages,
    });

    if let Some(parent) = args.out.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    fs::write(&args.out, serde_json::to_string_pretty(&payload)?)?;

    times_ms.sort_by(f64::total_cmp);
    let median_ms = times_ms.get(times_ms.len() / 2).copied().unwrap_or(0.0);
    let total_ms: f64 = times_ms.iter().sum();
    #[expect(
        clippy::print_stderr,
        reason = "benchmark CLI reports summary to stderr"
    )]
    {
        eprintln!(
            "p3_eval: {} pages, median={median_ms:.1}ms, total={total_ms:.1}ms, max_rss={:.1} MB, out={}",
            pages.len(),
            (max_rss_kb as f64) / 1024.0,
            args.out.display()
        );
    }

    Ok(())
}
