//! Embedded Indra Tiny ONNX models and inference wrappers.
//!
//! All six converted ONNX models and their JSON metadata are embedded at
//! compile time via `include_bytes!` and loaded lazily on first use with
//! [`std::sync::OnceLock`]. RTen types are kept private to this module so the
//! rest of the crate works exclusively with plain Rust slices and structs.

use std::sync::{Arc, OnceLock};

use rten::{Model, ModelOptions, NodeId, RunOptions, ThreadPool, Value, ValueOrView, op_registry};
use rten_tensor::prelude::*;

use crate::{Error, Result};

/// Fixed input height of the line recognizer (`rec.onnx`).
pub const REC_INPUT_HEIGHT: usize = 96;

/// Fixed input side length of the page orientation classifier (`orient.onnx`).
pub const ORIENT_INPUT_SIDE: usize = 768;

/// Number of orientation classes produced by `orient.onnx`.
pub const ORIENT_NUM_CLASSES: usize = 5;

/// Number of per-line geometric features expected by `order.onnx`.
pub const ORDER_FEAT_DIM: usize = 16;

/// Line thumbnail height expected by `order.onnx`.
pub const ORDER_THUMB_HEIGHT: usize = 12;

/// Line thumbnail width expected by `order.onnx`.
pub const ORDER_THUMB_WIDTH: usize = 48;

/// Number of layout classes produced by `order.onnx`.
pub const ORDER_NUM_CLASSES: usize = 10;

/// Number of per-word features expected by `tsr_rel.onnx`.
pub const TSR_REL_FEAT_DIM: usize = 41;

/// Number of bounding-box coordinates per word expected by `tsr_rel.onnx`.
pub const TSR_REL_BOX_DIM: usize = 4;

/// Maximum number of elements allowed in a single input tensor.
const MAX_TENSOR_ELEMENTS: usize = 64 * 1024 * 1024;

static DET_BYTES: &[u8] = include_bytes!("../weights/det.onnx");
static REC_BYTES: &[u8] = include_bytes!("../weights/rec.onnx");
static ORIENT_BYTES: &[u8] = include_bytes!("../weights/orient.onnx");
static ORDER_BYTES: &[u8] = include_bytes!("../weights/order.onnx");
static TSR_SPLIT_BYTES: &[u8] = include_bytes!("../weights/tsr_split.onnx");
static TSR_REL_BYTES: &[u8] = include_bytes!("../weights/tsr_rel.onnx");

static META_JSON: &str = include_str!("../weights/meta.json");
static TABLE_VERIFY_JSON: &str = include_str!("../weights/table_verify.json");
static REC_MAP_JSON: &str = include_str!("../weights/map.json");

static DET_MODEL: OnceLock<std::result::Result<Model, String>> = OnceLock::new();
static REC_MODEL: OnceLock<std::result::Result<Model, String>> = OnceLock::new();
static ORIENT_MODEL: OnceLock<std::result::Result<Model, String>> = OnceLock::new();
static ORDER_MODEL: OnceLock<std::result::Result<Model, String>> = OnceLock::new();
static TSR_SPLIT_MODEL: OnceLock<std::result::Result<Model, String>> = OnceLock::new();
static TSR_REL_MODEL: OnceLock<std::result::Result<Model, String>> = OnceLock::new();
static REC_CHAR_MAP: OnceLock<std::result::Result<Vec<i32>, String>> = OnceLock::new();

/// Raw `meta.json` embedded from Indra Tiny.
#[must_use]
pub fn meta_json() -> &'static str {
    META_JSON
}

/// Raw `table_verify.json` embedded from Indra Tiny.
#[must_use]
pub fn table_verify_json() -> &'static str {
    TABLE_VERIFY_JSON
}

/// Compact-class to vocabulary-id mapping extracted from `rec.onnx`.
///
/// # Errors
///
/// Returns [`Error::Model`] if the embedded `map.json` fails to parse.
pub fn rec_char_map() -> Result<&'static [i32]> {
    let parsed = REC_CHAR_MAP.get_or_init(|| {
        serde_json::from_str::<Vec<i32>>(REC_MAP_JSON)
            .map_err(|err| format!("failed to parse embedded map.json: {err}"))
    });
    match parsed {
        Ok(map) => Ok(map.as_slice()),
        Err(msg) => Err(Error::Model(msg.clone())),
    }
}

/// Output of the line detector (`det.onnx`).
#[derive(Debug, Clone)]
pub struct DetOutput {
    /// Number of output channels (always 3: text, kernel, picture).
    pub channels: usize,
    /// Output feature-map height.
    pub height: usize,
    /// Output feature-map width.
    pub width: usize,
    /// Contiguous `[channels, height, width]` float32 values.
    pub data: Vec<f32>,
}

/// Output of the line recognizer (`rec.onnx`).
#[derive(Debug, Clone)]
pub struct RecOutput {
    /// Batch size (`B`).
    pub batch: usize,
    /// Sequence length (`T`) after downsampling.
    pub steps: usize,
    /// Valid step count per batch item (`lengths`, length `B`).
    pub lengths: Vec<i32>,
    /// Greedy argmax vocabulary IDs mapped via `map.json`, shape `[B, T]`.
    pub ids: Vec<i32>,
    /// Softmax peak probability for each CTC-kept non-blank step within
    /// `lengths[b]`, shape `[B, T]` (`0.0` for blank, repeated, or padded steps).
    pub peak_probs: Vec<f32>,
}

/// Output of the page orientation classifier (`orient.onnx`).
#[derive(Debug, Clone)]
pub struct OrientOutput {
    /// Batch size (`B`).
    pub batch: usize,
    /// Number of orientation classes (always 5).
    pub classes: usize,
    /// Contiguous `[batch, classes]` class probabilities/logits.
    pub data: Vec<f32>,
}

/// Output of the layout and reading-order model (`order.onnx`).
#[derive(Debug, Clone)]
pub struct OrderOutput {
    /// Number of input lines (`N`).
    pub num_lines: usize,
    /// Pairwise reading-order logits, shape `[N, N]`.
    pub order_logits: Vec<f32>,
    /// Per-line layout class logits, shape `[N, 10]`.
    pub class_logits: Vec<f32>,
    /// Pairwise same-block logits, shape `[N, N]`.
    pub same_block_logits: Vec<f32>,
    /// Pairwise table relation logits, shape `[3, N, N]`.
    pub table_logits: Vec<f32>,
}

/// Output of the table grid splitter (`tsr_split.onnx`).
#[derive(Debug, Clone)]
pub struct TsrSplitOutput {
    /// Number of output channels (always 3).
    pub channels: usize,
    /// Output feature-map height.
    pub height: usize,
    /// Output feature-map width.
    pub width: usize,
    /// Contiguous `[channels, height, width]` float32 logits.
    pub data: Vec<f32>,
}

/// Output of the table cell-relation model (`tsr_rel.onnx`).
#[derive(Debug, Clone)]
pub struct TsrRelOutput {
    /// Number of table words/cells (`n`).
    pub num_items: usize,
    /// Pairwise relation logits, shape `[3, n, n]`.
    pub pair_logits: Vec<f32>,
    /// Per-item tag logits, shape `[n, 2]`.
    pub tag_logits: Vec<f32>,
}

/// Execution context for running the six embedded Indra Tiny models.
///
/// Cloning a `ModelRunner` is cheap and shares the configured thread pool.
#[derive(Clone, Default)]
pub struct ModelRunner {
    pool: Option<Arc<ThreadPool>>,
}

impl std::fmt::Debug for ModelRunner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ModelRunner")
            .field("custom_pool", &self.pool.is_some())
            .finish()
    }
}

impl ModelRunner {
    /// Create a runner using RTen's default thread pool.
    #[must_use]
    pub fn new() -> Self {
        Self { pool: None }
    }

    /// Create a runner pinned to a specific number of worker threads.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidInput`] if `num_threads` is zero.
    pub fn with_threads(num_threads: usize) -> Result<Self> {
        if num_threads == 0 {
            return Err(Error::InvalidInput(
                "thread count must be at least 1".to_string(),
            ));
        }
        Ok(Self {
            pool: Some(Arc::new(ThreadPool::with_num_threads(num_threads))),
        })
    }

    /// Run the line detector (`det.onnx`) on a `[1, 1, height, width]` input.
    ///
    /// # Errors
    ///
    /// Returns an error if input dimensions are invalid, the model fails to
    /// load or run, or the output shape is not `[1, 3, h, w]`.
    pub fn run_det(&self, input: &[f32], height: usize, width: usize) -> Result<DetOutput> {
        validate_shape("det.x", &[1, 1, height, width], input.len())?;
        let model = get_model(&DET_MODEL, "det", DET_BYTES)?;
        let x_id = node_id(model, "det", "x")?;
        let out_id = node_id(model, "det", "out")?;

        let x = make_f32_value("det", "x", &[1, 1, height, width], input)?;
        let outputs = self.exec(model, "det", vec![(x_id, x.into())], &[out_id])?;
        let out_val = outputs.first().ok_or_else(|| Error::InvalidShape {
            model: "det",
            output: "out",
            detail: "missing output tensor".to_string(),
        })?;

        let (shape, data) = extract_f32_tensor("det", "out", out_val)?;
        match shape.as_slice() {
            &[1, 3, h, w] => Ok(DetOutput {
                channels: 3,
                height: h,
                width: w,
                data,
            }),
            other => Err(Error::InvalidShape {
                model: "det",
                output: "out",
                detail: format!("expected [1, 3, h, w], got {other:?}"),
            }),
        }
    }

    /// Run the line recognizer (`rec.onnx`) on a `[batch, 1, 96, width]` batch.
    ///
    /// Uses the Phase 0 fast path: requests only `lengths` and the compact
    /// 973-class inner output `_35a`, selects argmax in Rust, maps indices via
    /// `map.json`, and computes softmax peak probability on CTC-kept steps.
    ///
    /// # Errors
    ///
    /// Returns an error if input dimensions are invalid, the model fails to
    /// load or run, or output tensor shapes are unexpected.
    pub fn run_rec(
        &self,
        input: &[f32],
        batch: usize,
        width: usize,
        widths: &[i32],
    ) -> Result<RecOutput> {
        validate_shape("rec.x", &[batch, 1, REC_INPUT_HEIGHT, width], input.len())?;
        if widths.len() != batch {
            return Err(Error::InvalidInput(format!(
                "rec.widths length {} does not match batch {batch}",
                widths.len()
            )));
        }
        let char_map = rec_char_map()?;
        let model = get_model(&REC_MODEL, "rec", REC_BYTES)?;
        let x_id = node_id(model, "rec", "x")?;
        let widths_id = node_id(model, "rec", "widths")?;
        let lengths_id = node_id(model, "rec", "lengths")?;
        let scores_id = node_id(model, "rec", "_35a")?;

        let x = make_f32_value("rec", "x", &[batch, 1, REC_INPUT_HEIGHT, width], input)?;
        let w = make_i32_value("rec", "widths", &[batch], widths)?;

        let outputs = self.exec(
            model,
            "rec",
            vec![(x_id, x.into()), (widths_id, w.into())],
            &[lengths_id, scores_id],
        )?;
        let (lengths_val, scores_val) = match outputs.as_slice() {
            [a, b] => (a, b),
            other => {
                return Err(Error::InvalidShape {
                    model: "rec",
                    output: "lengths/_35a",
                    detail: format!("expected 2 outputs, got {}", other.len()),
                });
            }
        };

        let (len_shape, lengths) = extract_i32_tensor("rec", "lengths", lengths_val)?;
        if len_shape.as_slice() != [batch] {
            return Err(Error::InvalidShape {
                model: "rec",
                output: "lengths",
                detail: format!("expected [{batch}], got {len_shape:?}"),
            });
        }

        let (score_shape, scores) = extract_f32_tensor("rec", "_35a", scores_val)?;
        let (out_batch, steps, classes) = match score_shape.as_slice() {
            &[b, t, c] if b == batch && c == char_map.len() => (b, t, c),
            other => {
                return Err(Error::InvalidShape {
                    model: "rec",
                    output: "_35a",
                    detail: format!("expected [{batch}, T, {}], got {other:?}", char_map.len()),
                });
            }
        };

        let total_steps = checked_product(&[out_batch, steps], "rec._35a")?;
        let mut ids = Vec::with_capacity(total_steps);
        let mut peak_probs = Vec::with_capacity(total_steps);

        for (b_idx, &raw_len) in lengths.iter().enumerate() {
            let valid_len = usize::try_from(raw_len).unwrap_or(0).min(steps);
            let mut prev_id: i32 = -1;
            for t in 0..steps {
                let row_start = (b_idx * steps + t) * classes;
                let row = scores.get(row_start..row_start + classes).ok_or_else(|| {
                    Error::InvalidShape {
                        model: "rec",
                        output: "_35a",
                        detail: "score buffer shorter than shape".to_string(),
                    }
                })?;
                let (best_compact, max_val) = argmax_f32(row);
                let mapped_id = *char_map.get(best_compact).ok_or_else(|| {
                    Error::Model(format!(
                        "rec compact class {best_compact} out of range for map length {}",
                        char_map.len()
                    ))
                })?;
                ids.push(mapped_id);

                if t < valid_len && mapped_id != 0 && mapped_id != prev_id {
                    peak_probs.push(peak_prob_row(row, max_val));
                } else {
                    peak_probs.push(0.0);
                }
                prev_id = mapped_id;
            }
        }

        Ok(RecOutput {
            batch: out_batch,
            steps,
            lengths,
            ids,
            peak_probs,
        })
    }

    /// Run the page orientation classifier (`orient.onnx`) on a
    /// `[batch, 1, 768, 768]` input.
    ///
    /// # Errors
    ///
    /// Returns an error if input dimensions are invalid, the model fails to
    /// load or run, or the output shape is not `[batch, 5]`.
    pub fn run_orient(&self, input: &[f32], batch: usize) -> Result<OrientOutput> {
        validate_shape(
            "orient.x",
            &[batch, 1, ORIENT_INPUT_SIDE, ORIENT_INPUT_SIDE],
            input.len(),
        )?;
        let model = get_model(&ORIENT_MODEL, "orient", ORIENT_BYTES)?;
        let x_id = node_id(model, "orient", "x")?;
        let p_id = node_id(model, "orient", "p")?;

        let x = make_f32_value(
            "orient",
            "x",
            &[batch, 1, ORIENT_INPUT_SIDE, ORIENT_INPUT_SIDE],
            input,
        )?;
        let outputs = self.exec(model, "orient", vec![(x_id, x.into())], &[p_id])?;
        let p_val = outputs.first().ok_or_else(|| Error::InvalidShape {
            model: "orient",
            output: "p",
            detail: "missing output tensor".to_string(),
        })?;

        let (shape, data) = extract_f32_tensor("orient", "p", p_val)?;
        match shape.as_slice() {
            &[b, c] if b == batch && c == ORIENT_NUM_CLASSES => Ok(OrientOutput {
                batch: b,
                classes: c,
                data,
            }),
            other => Err(Error::InvalidShape {
                model: "orient",
                output: "p",
                detail: format!("expected [{batch}, {ORIENT_NUM_CLASSES}], got {other:?}"),
            }),
        }
    }

    /// Run the layout and reading-order model (`order.onnx`) on `n` lines.
    ///
    /// Expected input shapes:
    /// - `feats`: `[1, n, 16]`
    /// - `mask`: `[1, n]`
    /// - `thumbs`: `[1, n, 1, 12, 48]`
    /// - `has_img`: `[1, n]`
    ///
    /// # Errors
    ///
    /// Returns an error if input lengths do not match `n`, the model fails to
    /// load or run, or output tensor shapes are unexpected.
    pub fn run_order(
        &self,
        feats: &[f32],
        mask: &[bool],
        thumbs: &[f32],
        has_img: &[f32],
        n: usize,
    ) -> Result<OrderOutput> {
        validate_shape("order.feats", &[1, n, ORDER_FEAT_DIM], feats.len())?;
        validate_shape("order.mask", &[1, n], mask.len())?;
        validate_shape(
            "order.thumbs",
            &[1, n, 1, ORDER_THUMB_HEIGHT, ORDER_THUMB_WIDTH],
            thumbs.len(),
        )?;
        validate_shape("order.has_img", &[1, n], has_img.len())?;

        let model = get_model(&ORDER_MODEL, "order", ORDER_BYTES)?;
        let feats_id = node_id(model, "order", "feats")?;
        let mask_id = node_id(model, "order", "mask")?;
        let thumbs_id = node_id(model, "order", "thumbs")?;
        let has_img_id = node_id(model, "order", "has_img")?;

        let a_id = node_id(model, "order", "a")?;
        let cls_id = node_id(model, "order", "cls")?;
        let same_id = node_id(model, "order", "same")?;
        let tab_id = node_id(model, "order", "tab")?;

        let feats_val = make_f32_value("order", "feats", &[1, n, ORDER_FEAT_DIM], feats)?;
        let mask_i32: Vec<i32> = mask.iter().map(|&b| i32::from(b)).collect();
        let mask_val = make_i32_value("order", "mask", &[1, n], &mask_i32)?;
        let thumbs_val = make_f32_value(
            "order",
            "thumbs",
            &[1, n, 1, ORDER_THUMB_HEIGHT, ORDER_THUMB_WIDTH],
            thumbs,
        )?;
        let has_img_val = make_f32_value("order", "has_img", &[1, n], has_img)?;

        let outputs = self.exec(
            model,
            "order",
            vec![
                (feats_id, feats_val.into()),
                (mask_id, mask_val.into()),
                (thumbs_id, thumbs_val.into()),
                (has_img_id, has_img_val.into()),
            ],
            &[a_id, cls_id, same_id, tab_id],
        )?;
        let [a_val, cls_val, same_val, tab_val] = outputs.as_slice() else {
            return Err(Error::InvalidShape {
                model: "order",
                output: "all",
                detail: format!("expected 4 outputs, got {}", outputs.len()),
            });
        };

        let (a_shape, order_logits) = extract_f32_tensor("order", "a", a_val)?;
        if a_shape.as_slice() != [1, n, n] {
            return Err(Error::InvalidShape {
                model: "order",
                output: "a",
                detail: format!("expected [1, {n}, {n}], got {a_shape:?}"),
            });
        }

        let (cls_shape, class_logits) = extract_f32_tensor("order", "cls", cls_val)?;
        if cls_shape.as_slice() != [1, n, ORDER_NUM_CLASSES] {
            return Err(Error::InvalidShape {
                model: "order",
                output: "cls",
                detail: format!("expected [1, {n}, {ORDER_NUM_CLASSES}], got {cls_shape:?}"),
            });
        }

        let (same_shape, same_block_logits) = extract_f32_tensor("order", "same", same_val)?;
        if same_shape.as_slice() != [1, n, n] {
            return Err(Error::InvalidShape {
                model: "order",
                output: "same",
                detail: format!("expected [1, {n}, {n}], got {same_shape:?}"),
            });
        }

        let (tab_shape, table_logits) = extract_f32_tensor("order", "tab", tab_val)?;
        if tab_shape.as_slice() != [1, 3, n, n] {
            return Err(Error::InvalidShape {
                model: "order",
                output: "tab",
                detail: format!("expected [1, 3, {n}, {n}], got {tab_shape:?}"),
            });
        }

        Ok(OrderOutput {
            num_lines: n,
            order_logits,
            class_logits,
            same_block_logits,
            table_logits,
        })
    }

    /// Run the table grid splitter (`tsr_split.onnx`) on a `[1, 1, height, width]` input.
    ///
    /// # Errors
    ///
    /// Returns an error if input dimensions are invalid, the model fails to
    /// load or run, or the output shape is not `[1, 3, h2, w2]`.
    pub fn run_tsr_split(
        &self,
        input: &[f32],
        height: usize,
        width: usize,
    ) -> Result<TsrSplitOutput> {
        validate_shape("tsr_split.x", &[1, 1, height, width], input.len())?;
        let model = get_model(&TSR_SPLIT_MODEL, "tsr_split", TSR_SPLIT_BYTES)?;
        let x_id = node_id(model, "tsr_split", "x")?;
        let logits_id = node_id(model, "tsr_split", "logits")?;

        let x = make_f32_value("tsr_split", "x", &[1, 1, height, width], input)?;
        let outputs = self.exec(model, "tsr_split", vec![(x_id, x.into())], &[logits_id])?;
        let logits_val = outputs.first().ok_or_else(|| Error::InvalidShape {
            model: "tsr_split",
            output: "logits",
            detail: "missing output tensor".to_string(),
        })?;

        let (shape, data) = extract_f32_tensor("tsr_split", "logits", logits_val)?;
        match shape.as_slice() {
            &[1, 3, h, w] => Ok(TsrSplitOutput {
                channels: 3,
                height: h,
                width: w,
                data,
            }),
            other => Err(Error::InvalidShape {
                model: "tsr_split",
                output: "logits",
                detail: format!("expected [1, 3, h, w], got {other:?}"),
            }),
        }
    }

    /// Run the table cell-relation model (`tsr_rel.onnx`) on `n` items.
    ///
    /// Expected input shapes:
    /// - `feat`: `[1, n, 41]`
    /// - `box_coords`: `[1, n, 4]`
    /// - `wid`: `[1, n]`
    ///
    /// # Errors
    ///
    /// Returns an error if input lengths do not match `n`, the model fails to
    /// load or run, or output tensor shapes are unexpected.
    pub fn run_tsr_rel(
        &self,
        feat: &[f32],
        box_coords: &[f32],
        wid: &[i32],
        n: usize,
    ) -> Result<TsrRelOutput> {
        validate_shape("tsr_rel.feat", &[1, n, TSR_REL_FEAT_DIM], feat.len())?;
        validate_shape("tsr_rel.box", &[1, n, TSR_REL_BOX_DIM], box_coords.len())?;
        validate_shape("tsr_rel.wid", &[1, n], wid.len())?;

        let model = get_model(&TSR_REL_MODEL, "tsr_rel", TSR_REL_BYTES)?;
        let feat_id = node_id(model, "tsr_rel", "feat")?;
        let box_id = node_id(model, "tsr_rel", "box")?;
        let wid_id = node_id(model, "tsr_rel", "wid")?;
        let pair_id = node_id(model, "tsr_rel", "pair")?;
        let tag_id = node_id(model, "tsr_rel", "tag")?;

        let feat_val = make_f32_value("tsr_rel", "feat", &[1, n, TSR_REL_FEAT_DIM], feat)?;
        let box_val = make_f32_value("tsr_rel", "box", &[1, n, TSR_REL_BOX_DIM], box_coords)?;
        let wid_val = make_i32_value("tsr_rel", "wid", &[1, n], wid)?;

        let outputs = self.exec(
            model,
            "tsr_rel",
            vec![
                (feat_id, feat_val.into()),
                (box_id, box_val.into()),
                (wid_id, wid_val.into()),
            ],
            &[pair_id, tag_id],
        )?;
        let [pair_val, tag_val] = outputs.as_slice() else {
            return Err(Error::InvalidShape {
                model: "tsr_rel",
                output: "pair/tag",
                detail: format!("expected 2 outputs, got {}", outputs.len()),
            });
        };

        let (pair_shape, pair_logits) = extract_f32_tensor("tsr_rel", "pair", pair_val)?;
        if pair_shape.as_slice() != [1, 3, n, n] {
            return Err(Error::InvalidShape {
                model: "tsr_rel",
                output: "pair",
                detail: format!("expected [1, 3, {n}, {n}], got {pair_shape:?}"),
            });
        }

        let (tag_shape, tag_logits) = extract_f32_tensor("tsr_rel", "tag", tag_val)?;
        if tag_shape.as_slice() != [1, n, 2] {
            return Err(Error::InvalidShape {
                model: "tsr_rel",
                output: "tag",
                detail: format!("expected [1, {n}, 2], got {tag_shape:?}"),
            });
        }

        Ok(TsrRelOutput {
            num_items: n,
            pair_logits,
            tag_logits,
        })
    }

    fn exec<'a>(
        &self,
        model: &Model,
        name: &'static str,
        inputs: Vec<(NodeId, ValueOrView<'a>)>,
        outputs: &[NodeId],
    ) -> Result<Vec<Value>> {
        let opts = self
            .pool
            .as_ref()
            .map(|pool| RunOptions::default().with_thread_pool(Some(Arc::clone(pool))));
        model
            .run(inputs, outputs, opts)
            .map_err(|err| Error::Model(format!("{name} inference failed: {err}")))
    }
}

fn get_model<'a>(
    cell: &'a OnceLock<std::result::Result<Model, String>>,
    name: &'static str,
    bytes: &'static [u8],
) -> Result<&'a Model> {
    let loaded = cell.get_or_init(|| {
        // Only the operators the six models use: this keeps the binary smaller.
        let ops = op_registry!(
            Abs,
            Add,
            And,
            ArgMax,
            AveragePool,
            BatchNormalization,
            Cast,
            Clip,
            Concat,
            ConstantOfShape,
            Conv,
            Cos,
            DepthToSpace,
            DequantizeLinear,
            Div,
            Equal,
            Erf,
            Flatten,
            Gather,
            Gemm,
            HardSwish,
            LayerNormalization,
            Less,
            MatMul,
            Max,
            MaxPool,
            Min,
            Mod,
            Mul,
            Not,
            Pow,
            Range,
            ReduceMean,
            ReduceSum,
            Relu,
            Reshape,
            Resize,
            Shape,
            Sigmoid,
            Sin,
            Slice,
            Softmax,
            Softplus,
            Split,
            Sqrt,
            Squeeze,
            Sub,
            Transpose,
            Unsqueeze,
            Where,
            Xor
        );
        ModelOptions::with_ops(ops)
            .load_static_slice(bytes)
            .map_err(|err| format!("failed to load embedded {name}.onnx: {err}"))
    });
    match loaded {
        Ok(model) => Ok(model),
        Err(msg) => Err(Error::Model(msg.clone())),
    }
}

fn node_id(model: &Model, model_name: &'static str, node_name: &'static str) -> Result<NodeId> {
    model
        .node_id(node_name)
        .map_err(|err| Error::Model(format!("{model_name} missing node {node_name}: {err}")))
}

fn checked_product(dims: &[usize], label: &'static str) -> Result<usize> {
    let mut total: usize = 1;
    for &dim in dims {
        if dim == 0 {
            return Err(Error::InvalidInput(format!(
                "{label} has zero dimension in {dims:?}"
            )));
        }
        total = total.checked_mul(dim).ok_or(Error::LimitExceeded {
            what: label,
            actual: usize::MAX,
            limit: MAX_TENSOR_ELEMENTS,
        })?;
        if total > MAX_TENSOR_ELEMENTS {
            return Err(Error::LimitExceeded {
                what: label,
                actual: total,
                limit: MAX_TENSOR_ELEMENTS,
            });
        }
    }
    Ok(total)
}

fn validate_shape(label: &'static str, dims: &[usize], actual_len: usize) -> Result<()> {
    let expected = checked_product(dims, label)?;
    if actual_len != expected {
        return Err(Error::InvalidInput(format!(
            "{label} length {actual_len} does not match shape {dims:?} (expected {expected})"
        )));
    }
    Ok(())
}

fn make_f32_value(
    model: &'static str,
    input: &'static str,
    shape: &[usize],
    data: &[f32],
) -> Result<Value> {
    Value::from_shape(shape, data.to_vec()).map_err(|err| {
        Error::Model(format!(
            "failed to build {model}.{input} tensor {shape:?}: {err}"
        ))
    })
}

fn make_i32_value(
    model: &'static str,
    input: &'static str,
    shape: &[usize],
    data: &[i32],
) -> Result<Value> {
    Value::from_shape(shape, data.to_vec()).map_err(|err| {
        Error::Model(format!(
            "failed to build {model}.{input} tensor {shape:?}: {err}"
        ))
    })
}

fn extract_f32_tensor(
    model: &'static str,
    output: &'static str,
    value: &Value,
) -> Result<(Vec<usize>, Vec<f32>)> {
    let Value::FloatTensor(tensor) = value else {
        return Err(Error::InvalidShape {
            model,
            output,
            detail: "expected float32 tensor".to_string(),
        });
    };
    let shape = tensor.shape().to_vec();
    let data = match tensor.view().data() {
        Some(slice) => slice.to_vec(),
        None => tensor.to_vec(),
    };
    Ok((shape, data))
}

fn extract_i32_tensor(
    model: &'static str,
    output: &'static str,
    value: &Value,
) -> Result<(Vec<usize>, Vec<i32>)> {
    let Value::Int32Tensor(tensor) = value else {
        return Err(Error::InvalidShape {
            model,
            output,
            detail: "expected int32 tensor".to_string(),
        });
    };
    let shape = tensor.shape().to_vec();
    let data = match tensor.view().data() {
        Some(slice) => slice.to_vec(),
        None => tensor.to_vec(),
    };
    Ok((shape, data))
}

/// Find the first index achieving the maximum finite value in `row`.
///
/// Uses an 8-lane accumulator so LLVM auto-vectorizes the scan, matching
/// the Phase 0 fast path without any unchecked indexing.
fn argmax_f32(row: &[f32]) -> (usize, f32) {
    let (chunks, rem) = row.as_chunks::<8>();
    let lanes = chunks
        .iter()
        .fold([f32::NEG_INFINITY; 8], |mut acc, chunk| {
            for (dst, &val) in acc.iter_mut().zip(chunk.iter()) {
                if val > *dst {
                    *dst = val;
                }
            }
            acc
        });
    let max_val = lanes
        .into_iter()
        .chain(rem.iter().copied())
        .fold(f32::NEG_INFINITY, f32::max);
    let best_idx = row.iter().position(|&x| x == max_val).unwrap_or(0);
    (best_idx, max_val)
}

/// Compute softmax peak probability `1 / sum_i exp(row[i] - max_val)`.
fn peak_prob_row(row: &[f32], max_val: f32) -> f32 {
    let denom: f32 = row.iter().map(|&v| (v - max_val).exp()).sum();
    if denom > 0.0 && denom.is_finite() {
        1.0_f32 / denom
    } else {
        0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_metadata_parses() {
        let meta: serde_json::Value = serde_json::from_str(meta_json()).unwrap();
        assert_eq!(meta["det_long_side"], 1024);

        let tv: serde_json::Value = serde_json::from_str(table_verify_json()).unwrap();
        assert!(tv.is_object());

        let map = rec_char_map().unwrap();
        assert_eq!(map.len(), 973);
        assert_eq!(map[0], 0);
    }

    #[test]
    fn thread_count_zero_rejected() {
        assert!(ModelRunner::with_threads(0).is_err());
        assert!(ModelRunner::with_threads(1).is_ok());
    }

    #[test]
    fn smoke_all_six_models() {
        let runner = ModelRunner::with_threads(1).unwrap();

        // 1. det: [1, 1, 64, 64]
        let det_in = vec![0.5_f32; 64 * 64];
        let det_out = runner.run_det(&det_in, 64, 64).unwrap();
        assert_eq!(det_out.channels, 3);
        assert!(det_out.height > 0 && det_out.width > 0);
        assert_eq!(det_out.data.len(), 3 * det_out.height * det_out.width);

        // 2. rec: [2, 1, 96, 64]
        let rec_in = vec![0.5_f32; 2 * REC_INPUT_HEIGHT * 64];
        let rec_out = runner.run_rec(&rec_in, 2, 64, &[64, 48]).unwrap();
        assert_eq!(rec_out.batch, 2);
        assert!(rec_out.steps > 0);
        assert_eq!(rec_out.lengths.len(), 2);
        assert_eq!(rec_out.ids.len(), 2 * rec_out.steps);
        assert_eq!(rec_out.peak_probs.len(), 2 * rec_out.steps);

        // 3. orient: [1, 1, 768, 768]
        let orient_in = vec![0.5_f32; ORIENT_INPUT_SIDE * ORIENT_INPUT_SIDE];
        let orient_out = runner.run_orient(&orient_in, 1).unwrap();
        assert_eq!(orient_out.batch, 1);
        assert_eq!(orient_out.classes, ORIENT_NUM_CLASSES);
        assert_eq!(orient_out.data.len(), ORIENT_NUM_CLASSES);

        // 4. order: n = 3 lines
        let n = 3;
        let feats = vec![0.1_f32; n * ORDER_FEAT_DIM];
        let mask = vec![true; n];
        let thumbs = vec![0.5_f32; n * ORDER_THUMB_HEIGHT * ORDER_THUMB_WIDTH];
        let has_img = vec![1.0_f32; n];
        let order_out = runner
            .run_order(&feats, &mask, &thumbs, &has_img, n)
            .unwrap();
        assert_eq!(order_out.num_lines, n);
        assert_eq!(order_out.order_logits.len(), n * n);
        assert_eq!(order_out.class_logits.len(), n * ORDER_NUM_CLASSES);
        assert_eq!(order_out.same_block_logits.len(), n * n);
        assert_eq!(order_out.table_logits.len(), 3 * n * n);

        // 5. tsr_split: [1, 1, 64, 64]
        let split_in = vec![0.5_f32; 64 * 64];
        let split_out = runner.run_tsr_split(&split_in, 64, 64).unwrap();
        assert_eq!(split_out.channels, 3);
        assert!(split_out.height > 0 && split_out.width > 0);
        assert_eq!(split_out.data.len(), 3 * split_out.height * split_out.width);

        // 6. tsr_rel: n = 4 items
        let m = 4;
        let rel_feat = vec![0.1_f32; m * TSR_REL_FEAT_DIM];
        let rel_box = vec![0.2_f32; m * TSR_REL_BOX_DIM];
        let rel_wid = vec![0_i32; m];
        let rel_out = runner
            .run_tsr_rel(&rel_feat, &rel_box, &rel_wid, m)
            .unwrap();
        assert_eq!(rel_out.num_items, m);
        assert_eq!(rel_out.pair_logits.len(), 3 * m * m);
        assert_eq!(rel_out.tag_logits.len(), m * 2);
    }

    #[test]
    fn rejects_zero_and_mismatched_shapes() {
        let runner = ModelRunner::new();
        assert!(runner.run_det(&[], 0, 64).is_err());
        assert!(runner.run_det(&[0.0; 10], 8, 8).is_err());
        assert!(runner.run_rec(&[0.0; 96 * 32], 1, 32, &[32, 32]).is_err());
        assert!(runner.run_orient(&[0.0; 10], 1).is_err());
        assert!(runner.run_order(&[], &[], &[], &[], 0).is_err());
        assert!(runner.run_tsr_split(&[], 0, 0).is_err());
        assert!(runner.run_tsr_rel(&[], &[], &[], 0).is_err());
    }
}
