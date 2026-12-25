//! Stage verification tests for `markitfast_ocr::tables`.
//!
//! Includes fast self-contained unit tests (empty table, 2x2 grid, merged cell
//! spans, false-table rejection, word hashing, cancellation) plus the ignored
//! 17-page M3 tables gate comparing against `benchmarks/ocr/.stage_ref/indra_stages/`.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use markitfast_ocr::Error;
use markitfast_ocr::layout::{BlockKind, LayoutOptions, layout};
use markitfast_ocr::model::{ModelRunner, ORDER_NUM_CLASSES};
use markitfast_ocr::raster::{BorderMode, Gray};
use markitfast_ocr::recognize::{RecognizeOptions, RecognizedLine, Token, Vocab, recognize_boxes};
use markitfast_ocr::tables::{
    ColSpanMode, ParsedHtmlCell, TSR_REL_VOCAB_SIZE, TableOptions, TableVerifier, TableWord,
    VerifyBlockInput, decode_table, parse_html_cells, parse_html_table, read_table,
    ruling_coverage, word_ids,
};
use serde_json::Value;

#[test]
fn empty_table_returns_none() {
    let runner = ModelRunner::with_threads(2).unwrap();
    let gray = Gray::filled(200, 100, 255).unwrap();

    // Zero lines -> Ok(None)
    let res = read_table(&runner, &gray, &[], &TableOptions::default(), None).unwrap();
    assert!(res.is_none());

    // Single word -> Ok(None)
    let vocab = Vocab::indra_tiny().unwrap();
    let a_id = vocab
        .chars()
        .iter()
        .position(|c| c == "A")
        .map(|i| i32::try_from(i + 1).unwrap())
        .unwrap();
    let one_word = vec![RecognizedLine {
        box_coords: [10.0, 10.0, 40.0, 24.0],
        text: "A".to_string(),
        conf: 0.99,
        tokens: vec![Token { id: a_id, x: 25.0 }],
    }];
    let res = read_table(&runner, &gray, &one_word, &TableOptions::default(), None).unwrap();
    assert!(res.is_none());

    // Direct decode with empty inputs -> None
    assert!(decode_table(&[], &[], &[], ColSpanMode::Rel2, &[]).is_none());
}

#[test]
fn simple_2x2_grid_decodes_cells_and_html() {
    // 4 words forming a 2x2 table:
    // Row 0 (header): "Item" (0), "Cost" (1)
    // Row 1 (body):   "Bolt" (2), "$5"   (3)
    let boxes = [
        [10.0, 10.0, 50.0, 24.0],
        [100.0, 10.0, 140.0, 24.0],
        [10.0, 40.0, 50.0, 54.0],
        [100.0, 40.0, 140.0, 54.0],
    ];
    let words: Vec<TableWord> = [
        ("Item", 0, 0, 2),
        ("Cost", 0, 1, 2),
        ("Bolt", 1, 0, 2),
        ("$5", 1, 1, 2),
    ]
    .into_iter()
    .enumerate()
    .map(|(i, (text, line, pos, line_words))| TableWord {
        box_coords: boxes[i],
        text: text.to_string(),
        line,
        pos,
        line_words,
    })
    .collect();

    let n = 4;
    let mut pair = vec![-5.0_f32; 3 * n * n];
    // SAME_ROW = 1: (0,1) and (2,3)
    for (a, b) in [(0, 1), (1, 0), (2, 3), (3, 2)] {
        pair[n * n + a * n + b] = 5.0;
    }
    // SAME_COL = 2: (0,2) and (1,3)
    for (a, b) in [(0, 2), (2, 0), (1, 3), (3, 1)] {
        pair[2 * n * n + a * n + b] = 5.0;
    }
    // Tags: [head, out] -> row 0 is header, none outside
    let tags = [
        5.0, -5.0, // word 0: head
        5.0, -5.0, // word 1: head
        -5.0, -5.0, // word 2: body
        -5.0, -5.0, // word 3: body
    ];

    let table = decode_table(&pair, &tags, &boxes, ColSpanMode::Rel2, &words).unwrap();
    assert_eq!(table.num_rows, 2);
    assert_eq!(table.num_cols, 2);
    assert_eq!(table.num_header_rows, 1);
    assert_eq!(table.cells.len(), 4);
    assert_eq!(
        table.html,
        "<table>\n<tr><th>Item</th><th>Cost</th></tr>\n<tr><td>Bolt</td><td>$5</td></tr>\n</table>"
    );
}

#[test]
fn merged_cell_rowspan_and_colspan() {
    // 3x3 table with:
    // - Cell 0 ("Metric") at (0,0) spanning rows 0..=1 (rowspan=2)
    // - Cell 1 ("Totals") at (0,1) spanning cols 1..=2 (colspan=2)
    // - Cell 2 ("Q1") at (1,1), Cell 3 ("Q2") at (1,2)
    // - Cell 4 ("Rev") at (2,0), Cell 5 ("10") at (2,1), Cell 6 ("20") at (2,2)
    let boxes = [
        [10.0, 10.0, 60.0, 50.0],   // 0: Metric (r0..=1, c0)
        [100.0, 10.0, 240.0, 24.0], // 1: Totals (r0, c1..=2)
        [100.0, 36.0, 140.0, 50.0], // 2: Q1 (r1, c1)
        [180.0, 36.0, 220.0, 50.0], // 3: Q2 (r1, c2)
        [10.0, 70.0, 60.0, 84.0],   // 4: Rev (r2, c0)
        [100.0, 70.0, 140.0, 84.0], // 5: 10 (r2, c1)
        [180.0, 70.0, 220.0, 84.0], // 6: 20 (r2, c2)
    ];
    let labels = ["Metric", "Totals", "Q1", "Q2", "Rev", "10", "20"];
    let words: Vec<TableWord> = labels
        .iter()
        .enumerate()
        .map(|(i, &t)| TableWord {
            box_coords: boxes[i],
            text: t.to_string(),
            line: i,
            pos: 0,
            line_words: 1,
        })
        .collect();

    let n = 7;
    let mut pair = vec![-5.0_f32; 3 * n * n];
    let set_sym = |p: &mut [f32], plane: usize, a: usize, b: usize, v: f32| {
        p[plane * n * n + a * n + b] = v;
        p[plane * n * n + b * n + a] = v;
    };

    // SAME_ROW:
    // row 0: {0, 1}, row 1: {2, 3} plus 0 has positive same_row with 2 and 3 (rowspan=2),
    // row 2: {4, 5, 6}
    set_sym(&mut pair, 1, 0, 1, 5.0);
    set_sym(&mut pair, 1, 2, 3, 5.0);
    set_sym(&mut pair, 1, 0, 2, 2.0);
    set_sym(&mut pair, 1, 0, 3, 2.0);
    set_sym(&mut pair, 1, 4, 5, 5.0);
    set_sym(&mut pair, 1, 4, 6, 5.0);
    set_sym(&mut pair, 1, 5, 6, 5.0);

    // SAME_COL:
    // col 0: {0, 4}, col 1: {2, 5}, col 2: {3, 6}, plus 1 has positive same_col with 2,5,3,6 (colspan=2)
    set_sym(&mut pair, 2, 0, 4, 5.0);
    set_sym(&mut pair, 2, 2, 5, 5.0);
    set_sym(&mut pair, 2, 3, 6, 5.0);
    set_sym(&mut pair, 2, 1, 2, 2.0);
    set_sym(&mut pair, 2, 1, 5, 2.0);
    set_sym(&mut pair, 2, 1, 3, 2.0);
    set_sym(&mut pair, 2, 1, 6, 2.0);

    // Header tags for words 0..=3, body for 4..=6.
    let mut tags = vec![-5.0_f32; 2 * n];
    for i in 0..4 {
        tags[i * 2] = 5.0;
    }

    let table = decode_table(&pair, &tags, &boxes, ColSpanMode::Rel2, &words).unwrap();
    assert_eq!(table.num_rows, 3);
    assert_eq!(table.num_cols, 3);
    assert_eq!(table.num_header_rows, 2);

    let parsed = parse_html_cells(&table.html);
    assert_eq!(parsed.len(), 7);
    assert_eq!(
        parsed[0],
        ParsedHtmlCell {
            row: 0,
            col: 0,
            rowspan: 2,
            colspan: 1,
            is_header: true,
            text: "Metric".to_string(),
        }
    );
    assert_eq!(
        parsed[1],
        ParsedHtmlCell {
            row: 0,
            col: 1,
            rowspan: 1,
            colspan: 2,
            is_header: true,
            text: "Totals".to_string(),
        }
    );
}

#[test]
fn false_table_verifier_rejects_prose_and_accepts_real_table() {
    let verifier = TableVerifier::indra_tiny().unwrap();
    assert!(verifier.threshold() > 0.9);

    // 1. A real 5x4 numeric table with strong Table class logits -> NOT false.
    let mut real_boxes = Vec::new();
    let mut real_texts: Vec<String> = Vec::new();
    let mut real_logits = Vec::new();
    let mut real_html =
        String::from("<table>\n<tr><th>Item</th><th>Qty</th><th>Rate</th><th>Total</th></tr>\n");
    for r in 0..5 {
        let y0 = 100.0 + (r as f32) * 30.0;
        let y1 = y0 + 18.0;
        let vals = [
            format!("Part {r}"),
            format!("{}", r + 1),
            format!("$1{r}.00"),
            format!("${}.00", (r + 1) * 15),
        ];
        if r > 0 {
            real_html.push_str(&format!(
                "<tr><td>{}</td><td>{}</td><td>{}</td><td>{}</td></tr>\n",
                vals[0], vals[1], vals[2], vals[3]
            ));
        }
        for (c, v) in vals.into_iter().enumerate() {
            let x0 = 50.0 + (c as f32) * 120.0;
            real_boxes.push([x0, y0, x0 + 80.0, y1]);
            real_texts.push(v);
            let mut row_logits = [-4.0_f32; ORDER_NUM_CLASSES];
            row_logits[5] = 6.0; // TABLE class
            real_logits.extend_from_slice(&row_logits);
        }
    }
    real_html.push_str("</table>");
    let real_idx: Vec<usize> = (0..real_boxes.len()).collect();
    let real_text_refs: Vec<&str> = real_texts.iter().map(String::as_str).collect();
    let gray = Gray::filled(800, 1000, 255).unwrap();

    let real_input = VerifyBlockInput {
        block_line_indices: &real_idx,
        all_boxes: &real_boxes,
        all_texts: &real_text_refs,
        all_class_logits: &real_logits,
        html_table: &real_html,
        num_table_blocks: 1,
        heads_ok: false,
        from_tsr: true,
    };
    assert!(
        !verifier.is_false_table(&real_input, Some(&gray)),
        "well-formed 5x4 numeric table must not be rejected as false"
    );

    // 2. A degenerate 1-column prose paragraph mislabelled as Table (no TSR) -> rejected as false.
    let prose_boxes = [
        [50.0, 100.0, 720.0, 120.0],
        [50.0, 130.0, 710.0, 150.0],
        [50.0, 160.0, 680.0, 180.0],
    ];
    let prose_texts = [
        "This is an ordinary sentence that ends with a period.",
        "Another full-width prose line continuing the paragraph.",
        "Final concluding sentence of the paragraph.",
    ];
    let mut prose_logits = Vec::new();
    for _ in 0..3 {
        // Weakly Table (class 5 barely ahead of Text class 0)
        let mut row_logits = [-3.0_f32; ORDER_NUM_CLASSES];
        row_logits[0] = 0.8;
        row_logits[5] = 1.0;
        prose_logits.extend_from_slice(&row_logits);
    }
    let prose_html = "<table>\n<tr><td>This is an ordinary sentence that ends with a period.</td></tr>\n<tr><td>Another full-width prose line continuing the paragraph.</td></tr>\n<tr><td>Final concluding sentence of the paragraph.</td></tr>\n</table>";
    let prose_idx = [0, 1, 2];
    let prose_input = VerifyBlockInput {
        block_line_indices: &prose_idx,
        all_boxes: &prose_boxes,
        all_texts: &prose_texts,
        all_class_logits: &prose_logits,
        html_table: prose_html,
        num_table_blocks: 1,
        heads_ok: false,
        from_tsr: false,
    };
    assert!(
        verifier.is_false_table(&prose_input, Some(&gray)),
        "single-column prose block should be rejected as a false table"
    );

    // Also sanity-check ruling_coverage on an image with a horizontal black line.
    let mut ruled = Gray::filled(100, 50, 255).unwrap();
    for x in 10..90 {
        ruled.row_mut(25).unwrap()[x] = 0;
    }
    let (rh, rv) = ruling_coverage(&ruled, [10.0, 10.0, 90.0, 40.0]);
    assert!(rh > 0.0, "expected positive horizontal ruling coverage");
    assert_eq!(rv, 0.0, "expected zero vertical ruling coverage");

    // Sanity-check parse_html_table colspan expansion.
    let parsed = parse_html_table("<table><tr><th colspan=\"2\">A</th><th>B</th></tr></table>");
    assert_eq!(parsed, vec![vec!["A", "", "B"]]);
}

#[test]
fn word_ids_match_python_crc32_hash() {
    // Digits map to '0', lowercased, CRC32 % 4095 + 1; non-Latin letters map to 0.
    let ids = word_ids(
        &["Total", "total", "123.45", "999.00", "αβγ"],
        TSR_REL_VOCAB_SIZE,
    );
    assert_eq!(ids[0], ids[1]);
    assert_eq!(ids[2], ids[3]);
    assert!(ids[0] >= 1 && ids[0] < 4096);
    assert_eq!(ids[4], 0);
}

#[test]
fn cancel_callback_aborts_read_table() {
    let runner = ModelRunner::with_threads(2).unwrap();
    let gray = Gray::filled(200, 100, 255).unwrap();
    let mut cancel = || true;
    let err = read_table(
        &runner,
        &gray,
        &[],
        &TableOptions::default(),
        Some(&mut cancel),
    )
    .unwrap_err();
    assert!(matches!(err, Error::Cancelled));
}

// ---------------------------------------------------------------------------
// M3 Tables Gate (17 table pages in benchmarks/ocr/.stage_ref/indra_stages/)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod helpers {
    use super::*;

    pub fn repo_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..")
    }

    pub fn stages_dir() -> PathBuf {
        repo_root()
            .join("benchmarks")
            .join("ocr")
            .join(".stage_ref")
            .join("indra_stages")
    }

    pub fn pages_img_dir() -> PathBuf {
        repo_root()
            .join("tmp")
            .join("ocr-ref")
            .join("pages")
            .join("img")
    }

    pub fn load_pngs_gray(paths: &[PathBuf]) -> HashMap<String, Gray> {
        let venv_py = repo_root()
            .join("tmp")
            .join("ocr-ref")
            .join("indra")
            .join("venv")
            .join("bin")
            .join("python");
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
            .output()
            .unwrap_or_else(|e| panic!("failed to run {}: {e}", python.display()));
        assert!(
            output.status.success(),
            "python PNG decode failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );

        let buf = output.stdout;
        let mut pos = 0usize;
        let mut map = HashMap::with_capacity(paths.len());
        for path in paths {
            let w =
                usize::try_from(u32::from_le_bytes(buf[pos..pos + 4].try_into().unwrap())).unwrap();
            let h = usize::try_from(u32::from_le_bytes(
                buf[pos + 4..pos + 8].try_into().unwrap(),
            ))
            .unwrap();
            pos += 8;
            let nbytes = w * h;
            let gray = Gray::new(w, h, buf[pos..pos + nbytes].to_vec()).unwrap();
            pos += nbytes;
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            map.insert(name, gray);
        }
        map
    }

    /// Run Python Indra Tiny's `orient` + `detect` + `recognize` + `split_line` +
    /// `tidy_lines` on the 17 table pages to obtain the exact unrounded `(box, tokens)`
    /// inputs that Python passed into `table_rel.read_table`, since `.stage_ref` omits
    /// individual token `(id, x)` arrays and rounds `detect.boxes` to 2 decimals.
    pub fn load_python_table_blocks(
        page_specs: &[(String, PathBuf, Vec<String>)],
    ) -> HashMap<(String, String), Vec<RecognizedLine>> {
        let venv_py = repo_root()
            .join("tmp")
            .join("ocr-ref")
            .join("indra")
            .join("venv")
            .join("bin")
            .join("python");
        let model_dir = repo_root()
            .join("tmp")
            .join("ocr-ref")
            .join("indra")
            .join("indra_tiny");
        let req_json = serde_json::to_string(
            &page_specs
                .iter()
                .map(|(pid, path, keys)| {
                    serde_json::json!({
                        "page_id": pid,
                        "path": path.to_string_lossy(),
                        "keys": keys,
                    })
                })
                .collect::<Vec<_>>(),
        )
        .unwrap();

        let script = r#"
import json, os, sys
os.environ["HF_HUB_OFFLINE"] = "1"
import cv2, numpy as np, indra_ocr
from indra_ocr import pipeline as pl

model_dir = sys.argv[1]
specs = json.loads(sys.argv[2])
conv = indra_ocr.load(model_dir, threads=2, variant="tiny", mode="ocr", furniture=True)
ocr = conv.ocr

out = {}
for spec in specs:
    pid = spec["page_id"]
    gray = cv2.imread(spec["path"], cv2.IMREAD_GRAYSCALE)
    small = pl.preview(gray)
    init_skew = float(pl.estimate_skew(small, pool=getattr(ocr, "pool", None)))
    orient_img = pl.rotate_page(small, init_skew) if abs(init_skew) >= pl.DESKEW_MIN else small
    probs = ocr.orientation_probs(orient_img)
    k = 0
    if probs is not None:
        k = int(probs.argmax())
        if probs[k] <= ocr.orient_min:
            sideways = float(probs[1] + probs[3] + (probs[pl.VERTICAL] if len(probs) > pl.VERTICAL else 0.0))
            k = ocr.read_turn(gray, init_skew, small, probs) if sideways >= pl.SIDEWAYS_MASS else 0
        elif k == 2:
            k = ocr.read_half_turn(gray, init_skew, small)
    gray_u, k, _ = ocr._turn(gray, k, init_skew, small)
    boxes, _ = ocr.detect_all(gray_u)
    rec = ocr.recognize(gray_u, boxes, vertical=(k == pl.VERTICAL))
    nb, nrec = [], []
    cuts = ocr.gutter_cuts(boxes, rec) if len(boxes) else []
    for b, (text, conf, toks), at in zip(boxes, rec, cuts):
        for bx, tx, tk in ocr.split_line(b, toks, pl.SPLIT_GAP, at):
            nb.append(bx)
            nrec.append((tx, conf, tk))
    boxes, rec = pl.tidy_lines(np.array(nb, np.float32).reshape(-1, 4), nrec, False, ocr.vocab.index.get(" "))
    for key in spec["keys"]:
        blk = [int(x.strip()) for x in key.strip("()").split(",") if x.strip()]
        lines = []
        for idx in blk:
            b = boxes[idx]
            tx, cf, tks = rec[idx]
            lines.append({
                "box": [float(b[0]), float(b[1]), float(b[2]), float(b[3])],
                "text": tx,
                "conf": float(cf),
                "tokens": [[int(t[0]), float(t[1])] for t in tks],
            })
        out[f"{pid}::{key}"] = lines
sys.stdout.write(json.dumps(out))
sys.stdout.flush()
"#;

        let output = Command::new(&venv_py)
            .arg("-c")
            .arg(script)
            .arg(&model_dir)
            .arg(&req_json)
            .output()
            .unwrap_or_else(|e| panic!("failed to run {}: {e}", venv_py.display()));
        assert!(
            output.status.success(),
            "python table-block extraction failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );

        let parsed: HashMap<String, Vec<Value>> = serde_json::from_slice(&output.stdout).unwrap();
        let mut map = HashMap::with_capacity(parsed.len());
        for (compound_key, lines_val) in parsed {
            let (pid, key) = compound_key.split_once("::").unwrap();
            let mut lines = Vec::with_capacity(lines_val.len());
            for lv in lines_val {
                let b = lv["box"].as_array().unwrap();
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "page coordinates fit in f32"
                )]
                let box_coords = [
                    b[0].as_f64().unwrap() as f32,
                    b[1].as_f64().unwrap() as f32,
                    b[2].as_f64().unwrap() as f32,
                    b[3].as_f64().unwrap() as f32,
                ];
                let text = lv["text"].as_str().unwrap().to_string();
                #[expect(clippy::cast_possible_truncation, reason = "confidence fits in f32")]
                let conf = lv["conf"].as_f64().unwrap() as f32;
                let tokens = lv["tokens"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|tv| {
                        let arr = tv.as_array().unwrap();
                        #[expect(
                            clippy::cast_possible_truncation,
                            reason = "token id fits in i32 and x fits in f32"
                        )]
                        Token {
                            id: arr[0].as_i64().unwrap() as i32,
                            x: arr[1].as_f64().unwrap() as f32,
                        }
                    })
                    .collect();
                lines.push(RecognizedLine {
                    box_coords,
                    text,
                    conf,
                    tokens,
                });
            }
            map.insert((pid.to_string(), key.to_string()), lines);
        }
        map
    }
}

#[test]
#[ignore = "M3 tables gate (requires .stage_ref); run with --release -- --ignored --nocapture"]
#[expect(
    clippy::cast_possible_truncation,
    reason = "JSON box coordinates are page pixel floats fitting in f32"
)]
fn m3_tables_gate_17_pages() {
    let stages = helpers::stages_dir();
    let img_dir = helpers::pages_img_dir();
    assert!(
        stages.exists(),
        "missing stage_ref dir: {}",
        stages.display()
    );

    let mut page_files: Vec<PathBuf> = fs::read_dir(&stages)
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.extension().is_some_and(|ext| ext == "json")
                && p.file_name().is_some_and(|n| n != "index.json")
        })
        .collect();
    page_files.sort();

    let mut table_pages: Vec<(PathBuf, Value)> = Vec::new();
    let mut img_paths = Vec::new();
    for pf in page_files {
        let data: Value = serde_json::from_str(&fs::read_to_string(&pf).unwrap()).unwrap();
        let has_tables = data
            .get("tables")
            .and_then(Value::as_object)
            .is_some_and(|m| !m.is_empty());
        if has_tables {
            let fname = data["image"]["filename"].as_str().unwrap();
            img_paths.push(img_dir.join(fname));
            table_pages.push((pf, data));
        }
    }
    assert_eq!(
        table_pages.len(),
        17,
        "expected 17 table pages in stage_ref"
    );

    let page_specs: Vec<(String, PathBuf, Vec<String>)> = table_pages
        .iter()
        .map(|(_, data)| {
            let pid = data["page_id"].as_str().unwrap().to_string();
            let fname = data["image"]["filename"].as_str().unwrap();
            let keys: Vec<String> = data["tables"]
                .as_object()
                .unwrap()
                .keys()
                .cloned()
                .collect();
            (pid, img_dir.join(fname), keys)
        })
        .collect();
    let py_block_lines = helpers::load_python_table_blocks(&page_specs);

    let images = helpers::load_pngs_gray(&img_paths);
    let runner = ModelRunner::with_threads(2).unwrap();
    let rec_opts = RecognizeOptions::default();
    let lay_opts = LayoutOptions::default();
    let tab_opts = TableOptions::default();
    let verifier = TableVerifier::indra_tiny().unwrap();

    let mut total_py_cells = 0usize;
    let mut exact_match_cells = 0usize;
    let mut total_tables = 0usize;
    let mut exact_html_tables = 0usize;
    let mut verifier_checked = 0usize;
    let mut verifier_matched = 0usize;

    for (_pf, data) in &table_pages {
        let page_id = data["page_id"].as_str().unwrap();
        let fname = data["image"]["filename"].as_str().unwrap();
        let raw_gray = images.get(fname).unwrap();

        let rot_deg = data["orient"]["final_rotation_deg"].as_i64().unwrap_or(0);
        let skew_deg = data["orient"]["final_skew_deg"].as_f64().unwrap_or(0.0);
        let k = u8::try_from((rot_deg / 90).rem_euclid(4)).unwrap();
        let turned = if k != 0 {
            raw_gray.rot90((4 - k) % 4).unwrap()
        } else {
            raw_gray.clone()
        };
        let gray_u = if skew_deg.abs() >= 0.3 {
            turned.rotate(skew_deg, BorderMode::Replicate).unwrap()
        } else {
            turned
        };

        let raw_boxes: Vec<[f32; 4]> = data["detect"]["boxes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|b| {
                let arr = b.as_array().unwrap();
                [
                    arr[0].as_f64().unwrap() as f32,
                    arr[1].as_f64().unwrap() as f32,
                    arr[2].as_f64().unwrap() as f32,
                    arr[3].as_f64().unwrap() as f32,
                ]
            })
            .collect();
        let raw_rec = recognize_boxes(&runner, &gray_u, &raw_boxes, &rec_opts, None).unwrap();

        // Verify false-table decisions using layout() on raw_rec + TableVerifier::indra_tiny().
        let lay_res = layout(
            &runner,
            Some(&gray_u),
            (gray_u.width(), gray_u.height()),
            &raw_rec,
            &[],
            &lay_opts,
            None,
        )
        .unwrap();
        let all_boxes: Vec<[f32; 4]> = lay_res.lines.iter().map(|l| l.box_coords).collect();
        let all_texts: Vec<&str> = lay_res.lines.iter().map(|l| l.text.as_str()).collect();
        let rs_table_blocks: Vec<_> = lay_res
            .blocks
            .iter()
            .filter(|b| b.kind == BlockKind::Table)
            .collect();
        let py_final_tables = data["layout"]["blocks"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|b| b["label"].as_str() == Some("Table"))
            .count();
        let mut rs_kept_tables = 0usize;
        for blk in &rs_table_blocks {
            let blk_lines: Vec<RecognizedLine> = blk
                .line_indices
                .iter()
                .filter_map(|&idx| lay_res.lines.get(idx).cloned())
                .collect();
            let (html, from_tsr) = if blk.line_indices.len() >= 2 {
                match read_table(&runner, &gray_u, &blk_lines, &tab_opts, None).unwrap() {
                    Some(t) => (t.html, true),
                    None => (String::new(), false),
                }
            } else {
                (String::new(), false)
            };
            let v_input = VerifyBlockInput {
                block_line_indices: &blk.line_indices,
                all_boxes: &all_boxes,
                all_texts: &all_texts,
                all_class_logits: &lay_res.class_logits,
                html_table: &html,
                num_table_blocks: rs_table_blocks.len(),
                heads_ok: false,
                from_tsr,
            };
            if !verifier.is_false_table(&v_input, Some(&gray_u)) {
                rs_kept_tables += 1;
            }
        }
        verifier_checked += 1;
        if rs_kept_tables == py_final_tables {
            verifier_matched += 1;
        }

        let tables_map = data["tables"].as_object().unwrap();
        let mut page_py_cells = 0usize;
        let mut page_match_cells = 0usize;

        for (key, py_html_val) in tables_map {
            total_tables += 1;
            let py_html = py_html_val.as_str().unwrap();
            let blk_lines = py_block_lines
                .get(&(page_id.to_string(), key.clone()))
                .unwrap();

            let rs_table = read_table(&runner, &gray_u, blk_lines, &tab_opts, None).unwrap();
            let rs_html = rs_table.as_ref().map_or("", |t| t.html.as_str());

            if rs_html == py_html {
                exact_html_tables += 1;
            }

            let py_cells = parse_html_cells(py_html);
            let rs_cells = parse_html_cells(rs_html);
            let rs_by_pos: HashMap<(usize, usize), &ParsedHtmlCell> =
                rs_cells.iter().map(|c| ((c.row, c.col), c)).collect();

            for pc in &py_cells {
                total_py_cells += 1;
                page_py_cells += 1;
                if let Some(rc) = rs_by_pos.get(&(pc.row, pc.col))
                    && rc.rowspan == pc.rowspan
                    && rc.colspan == pc.colspan
                    && rc.text == pc.text
                {
                    exact_match_cells += 1;
                    page_match_cells += 1;
                }
            }
        }

        let pct = if page_py_cells == 0 {
            100.0
        } else {
            100.0 * (page_match_cells as f64) / (page_py_cells as f64)
        };
        println!(
            "{page_id:30} tables={} verify={rs_kept_tables}/{py_final_tables} cells={page_match_cells}/{page_py_cells} ({pct:.2}%)",
            tables_map.len()
        );
    }

    let overall_pct = 100.0 * (exact_match_cells as f64) / (total_py_cells.max(1) as f64);
    println!(
        "\nM3 Tables Gate Summary: {exact_match_cells}/{total_py_cells} cells matched ({overall_pct:.2}%), {exact_html_tables}/{total_tables} exact HTML tables, verifier {verifier_matched}/{verifier_checked} pages matched across {} pages",
        table_pages.len()
    );
    assert!(
        overall_pct >= 97.0,
        "M3 tables gate FAILED: {overall_pct:.2}% < 97.0%"
    );
}
