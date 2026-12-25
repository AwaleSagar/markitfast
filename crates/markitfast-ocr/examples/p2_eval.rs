//! Phase 2 end-to-end (`detect` + `recognize`) evaluator producing JSON
//! compatible with `benchmarks/ocr/score.py`.
//!
//! Usage:
//! ```sh
//! cargo run --release -p markitfast-ocr --example p2_eval -- \
//!     --img-dir tmp/ocr-ref/pages/img \
//!     --stage-ref benchmarks/ocr/.stage_ref/indra_stages \
//!     --threads 4 \
//!     --out benchmarks/ocr/.results/p2_rust.json
//! ```

use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use markitfast_ocr::detect::detect;
use markitfast_ocr::model::ModelRunner;
use markitfast_ocr::raster::{BorderMode, Gray};
use markitfast_ocr::recognize::{RecognizeOptions, recognize};
use serde_json::{Value, json};

type DynError = Box<dyn std::error::Error>;

struct Args {
    img_dir: PathBuf,
    stage_ref: Option<PathBuf>,
    threads: usize,
    out: PathBuf,
    engine: String,
}

fn parse_args() -> Result<Args, DynError> {
    let mut img_dir = PathBuf::from("tmp/ocr-ref/pages/img");
    let mut stage_ref: Option<PathBuf> = None;
    let mut threads = 4usize;
    let mut out = PathBuf::from("benchmarks/ocr/.results/p2_rust.json");
    let mut engine = "markitfast_p2".to_string();

    let mut it = env::args().skip(1);
    while let Some(flag) = it.next() {
        match flag.as_str() {
            "--img-dir" => {
                img_dir = PathBuf::from(it.next().ok_or("missing value for --img-dir")?);
            }
            "--stage-ref" => {
                stage_ref = Some(PathBuf::from(
                    it.next().ok_or("missing value for --stage-ref")?,
                ));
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
            other => {
                return Err(format!("unknown argument: {other}").into());
            }
        }
    }

    Ok(Args {
        img_dir,
        stage_ref,
        threads,
        out,
        engine,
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

fn load_orient_params(stage_ref: &Path, page_id: &str) -> Result<(u8, f64), DynError> {
    let path = stage_ref.join(format!("{page_id}.json"));
    if !path.exists() {
        return Ok((0, 0.0));
    }
    let rec: Value = serde_json::from_str(&fs::read_to_string(path)?)?;
    let k_u64 = rec
        .get("orient")
        .and_then(|o| o.get("chosen_k"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let k = u8::try_from(k_u64 % 4).unwrap_or(0);
    let skew = rec
        .get("orient")
        .and_then(|o| o.get("final_skew_deg"))
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    Ok((k, skew))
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
    let runner = ModelRunner::with_threads(args.threads)?;
    let load_ms = t_load.elapsed().as_secs_f64() * 1e3;

    let opts = RecognizeOptions::default();
    let mut pages = Vec::with_capacity(pngs.len());

    for img_path in &pngs {
        let page_id = img_path
            .file_stem()
            .and_then(|s| s.to_str())
            .ok_or("non-UTF-8 image filename")?
            .to_string();
        let raw_gray = images
            .get(img_path)
            .ok_or_else(|| format!("missing decoded image for {page_id}"))?;

        let mut gray = raw_gray.clone();
        if let Some(ref sdir) = args.stage_ref {
            let (k, skew) = load_orient_params(sdir, &page_id)?;
            if k != 0 {
                gray = gray.rot90(k)?;
            }
            if skew.abs() > 0.0 {
                gray = gray.rotate(skew, BorderMode::Replicate)?;
            }
        }

        let t0 = Instant::now();
        let det = detect(&runner, &gray)?;
        let lines = recognize(&runner, &gray, &det.lines, &opts, None)?;
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1e3;

        let text = lines
            .iter()
            .filter(|ln| !ln.text.is_empty())
            .map(|ln| ln.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");

        pages.push(json!({
            "img": img_path.display().to_string(),
            "page_id": page_id,
            "ms": [elapsed_ms],
            "text": text,
            "err": Value::Null,
        }));
    }

    let payload = json!({
        "engine": args.engine,
        "threads": args.threads,
        "iters": 1,
        "load_ms": load_ms,
        "pages": pages,
    });

    if let Some(parent) = args.out.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    fs::write(&args.out, serde_json::to_string_pretty(&payload)?)?;
    Ok(())
}
