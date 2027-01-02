//! Resource limits, bounded stream reading, and cumulative conversion tracking.
//!
//! Every converter handles untrusted inputs that may be malformed, deeply nested,
//! or constructed as decompression bombs. This module provides the shared limits
//! ([`ArchiveLimits`], [`PdfLimits`]), bounded I/O helpers ([`read_bounded`]), and
//! cumulative runtime tracking ([`ResourceTracker`], [`ConversionContext`]) used
//! across all converters and recursive sub-conversions.

use std::io::Read;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use crate::{ConversionOptions, DocumentConverterResult, Error, MarkItFast, Result, StreamInfo};

/// Default maximum input size in bytes (512 MiB).
pub const DEFAULT_MAX_INPUT_BYTES: usize = 512 * 1024 * 1024;
/// Default maximum unpacked bytes in [`ConversionOptions`] (2 GiB; bounded by [`ArchiveLimits`]).
pub const DEFAULT_MAX_UNPACKED_BYTES: usize = 2 * 1024 * 1024 * 1024;
/// Default maximum archive nesting depth in [`ConversionOptions`] (matches [`ArchiveLimits::max_depth`]).
pub const DEFAULT_MAX_NESTING_DEPTH: u32 = 16;

/// Chunk size (64 KiB) used for bounded streaming reads.
const READ_CHUNK_BYTES: usize = 64 * 1024;
/// Upper bound on any upfront buffer pre-allocation derived from untrusted metadata.
const MAX_INITIAL_CAPACITY: usize = 1024 * 1024;

/// Safety limits for archive formats (ZIP, DOCX, PPTX, XLSX, EPUB).
///
/// Defaults match Microsoft MarkItDown `v0.1.10`'s `ArchiveLimits`.
#[derive(Debug, Clone, PartialEq)]
pub struct ArchiveLimits {
    /// Maximum uncompressed bytes allowed for a single archive member (default: 32 MiB).
    pub max_member_bytes: usize,
    /// Maximum cumulative uncompressed bytes across an archive and nested archives (default: 128 MiB).
    pub max_total_bytes: usize,
    /// Maximum number of entries inspected across an archive and nested archives (default: 10,000).
    pub max_entries: usize,
    /// Maximum archive nesting depth (default: 16).
    pub max_depth: u32,
    /// Maximum allowed uncompressed-to-compressed ratio once [`Self::ratio_grace_bytes`] is exceeded.
    pub max_compression_ratio: f64,
    /// Uncompressed byte threshold below which compression ratio checks are skipped (default: 1 MiB).
    pub ratio_grace_bytes: usize,
}

impl Default for ArchiveLimits {
    fn default() -> Self {
        Self {
            max_member_bytes: 32 * 1024 * 1024,
            max_total_bytes: 128 * 1024 * 1024,
            max_entries: 10_000,
            max_depth: 16,
            max_compression_ratio: 100.0,
            ratio_grace_bytes: 1024 * 1024,
        }
    }
}

impl ArchiveLimits {
    /// Validate that all fields hold sensible, positive bounds.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Conversion`] if any numeric bound is zero or invalid.
    pub fn validate(&self) -> Result<()> {
        if self.max_member_bytes == 0 {
            return Err(Error::Conversion(
                "archive max_member_bytes must be positive".into(),
            ));
        }
        if self.max_total_bytes == 0 {
            return Err(Error::Conversion(
                "archive max_total_bytes must be positive".into(),
            ));
        }
        if self.max_entries == 0 {
            return Err(Error::Conversion(
                "archive max_entries must be positive".into(),
            ));
        }
        if self.max_depth == 0 {
            return Err(Error::Conversion(
                "archive max_depth must be positive".into(),
            ));
        }
        if !self.max_compression_ratio.is_finite() || self.max_compression_ratio < 1.0 {
            return Err(Error::Conversion(
                "archive max_compression_ratio must be finite and >= 1.0".into(),
            ));
        }
        Ok(())
    }
}

/// Safety limits for local PDF conversion.
///
/// Defaults match Microsoft MarkItDown `v0.1.10`'s `PdfLimits`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PdfLimits {
    /// Maximum PDF input size in bytes (default: 128 MiB).
    pub max_input_bytes: usize,
    /// Maximum extracted characters per page (default: 100,000).
    pub max_chars_per_page: usize,
    /// Maximum extracted characters across all pages (default: 2,000,000).
    pub max_total_chars: usize,
    /// Maximum final Markdown output characters (default: 10,000,000).
    pub max_output_chars: usize,
}

impl Default for PdfLimits {
    fn default() -> Self {
        Self {
            max_input_bytes: 128 * 1024 * 1024,
            max_chars_per_page: 100_000,
            max_total_chars: 2_000_000,
            max_output_chars: 10_000_000,
        }
    }
}

impl PdfLimits {
    /// Validate that all PDF limits are positive.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Conversion`] if any bound is zero.
    pub fn validate(&self) -> Result<()> {
        if self.max_input_bytes == 0
            || self.max_chars_per_page == 0
            || self.max_total_chars == 0
            || self.max_output_chars == 0
        {
            return Err(Error::Conversion("pdf limits must all be positive".into()));
        }
        Ok(())
    }
}

/// Maximum empty cells added to pad ragged table rows in one conversion.
///
/// Real cells cost input bytes, but one wide row makes every short row grow, so
/// padding alone can turn a small file into gigabytes of output.
const MAX_TABLE_PADDING_CELLS: usize = 8 * 1024 * 1024;

/// Cumulative budget for the empty cells that pad ragged table rows.
#[derive(Debug, Default)]
pub(crate) struct TableBudget {
    used: AtomicUsize,
}

impl TableBudget {
    /// Charge `cells` padding cells. Once exceeded, the budget stays exceeded.
    ///
    /// # Errors
    ///
    /// Returns [`Error::TablePaddingLimitExceeded`] when the budget is exhausted.
    pub(crate) fn charge(&self, cells: usize) -> Result<()> {
        let mut current = self.used.load(Ordering::Relaxed);
        while let Err(observed) = self.used.compare_exchange_weak(
            current,
            current.saturating_add(cells),
            Ordering::Relaxed,
            Ordering::Relaxed,
        ) {
            current = observed;
        }
        self.check()
    }

    /// Verify that no earlier charge exceeded the budget.
    ///
    /// # Errors
    ///
    /// Returns [`Error::TablePaddingLimitExceeded`] when the budget is exhausted.
    pub(crate) fn check(&self) -> Result<()> {
        if self.used.load(Ordering::Relaxed) > MAX_TABLE_PADDING_CELLS {
            return Err(Error::TablePaddingLimitExceeded {
                limit: MAX_TABLE_PADDING_CELLS,
            });
        }
        Ok(())
    }
}

/// Cumulative resource usage tracker shared across a top-level conversion and all
/// recursive sub-conversions (e.g. ZIP inside ZIP, DOCX inside ZIP).
#[derive(Debug)]
pub struct ResourceTracker {
    max_unpacked_bytes: usize,
    max_member_bytes: usize,
    max_entries: usize,
    max_nesting_depth: u32,
    max_compression_ratio: f64,
    ratio_grace_bytes: usize,
    unpacked_bytes: AtomicUsize,
    referenced_bytes: AtomicUsize,
    entries_seen: AtomicUsize,
    table_budget: TableBudget,
    deadline: Option<Instant>,
    timeout: Option<Duration>,
}

impl ResourceTracker {
    /// Create a new tracker initialized from `options`.
    pub fn from_options(options: &ConversionOptions) -> Self {
        let deadline = options
            .timeout
            .and_then(|dur| Instant::now().checked_add(dur));
        Self {
            max_unpacked_bytes: options.effective_max_unpacked_bytes(),
            max_member_bytes: options.archive_limits.max_member_bytes,
            max_entries: options.archive_limits.max_entries,
            max_nesting_depth: options.effective_max_nesting_depth(),
            max_compression_ratio: options.archive_limits.max_compression_ratio,
            ratio_grace_bytes: options.archive_limits.ratio_grace_bytes,
            unpacked_bytes: AtomicUsize::new(0),
            referenced_bytes: AtomicUsize::new(0),
            entries_seen: AtomicUsize::new(0),
            table_budget: TableBudget::default(),
            deadline,
            timeout: options.timeout,
        }
    }

    /// Shared budget for padding ragged table rows.
    pub(crate) fn table_budget(&self) -> &TableBudget {
        &self.table_budget
    }

    /// Cumulative unpacked bytes recorded so far.
    pub fn unpacked_bytes(&self) -> usize {
        self.unpacked_bytes.load(Ordering::Relaxed)
    }

    /// Remaining cumulative unpacked byte budget.
    pub fn remaining_unpacked_bytes(&self) -> usize {
        self.max_unpacked_bytes
            .saturating_sub(self.unpacked_bytes.load(Ordering::Relaxed))
    }

    /// Effective cumulative unpacked byte cap.
    pub fn max_unpacked_bytes(&self) -> usize {
        self.max_unpacked_bytes
    }

    /// Effective per-member unpacked byte cap.
    pub fn max_member_bytes(&self) -> usize {
        self.max_member_bytes
    }

    /// Effective cumulative archive entry count cap.
    pub fn max_entries(&self) -> usize {
        self.max_entries
    }

    /// Cumulative archive entries inspected so far.
    pub fn entries_seen(&self) -> usize {
        self.entries_seen.load(Ordering::Relaxed)
    }

    /// Effective maximum archive nesting depth.
    pub fn max_nesting_depth(&self) -> u32 {
        self.max_nesting_depth
    }

    /// Configured deadline, if a timeout was set.
    pub fn deadline(&self) -> Option<Instant> {
        self.deadline
    }

    /// Configured timeout duration, if any.
    pub fn timeout(&self) -> Option<Duration> {
        self.timeout
    }

    /// Verify that the conversion timeout has not elapsed.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Timeout`] if the configured deadline has passed.
    pub fn check_timeout(&self) -> Result<()> {
        if let (Some(deadline), Some(limit)) = (self.deadline, self.timeout)
            && Instant::now() >= deadline
        {
            return Err(Error::Timeout { limit });
        }
        Ok(())
    }

    /// Charge `bytes` against the cumulative unpacked-byte budget.
    ///
    /// # Errors
    ///
    /// Returns [`Error::UnpackedLimitExceeded`] if adding `bytes` exceeds the budget.
    pub fn record_unpacked_bytes(&self, bytes: usize) -> Result<()> {
        let mut current = self.unpacked_bytes.load(Ordering::Relaxed);
        loop {
            let next = match current.checked_add(bytes) {
                Some(sum) if sum <= self.max_unpacked_bytes => sum,
                _ => {
                    return Err(Error::UnpackedLimitExceeded {
                        limit: self.max_unpacked_bytes,
                    });
                }
            };
            match self.unpacked_bytes.compare_exchange_weak(
                current,
                next,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => return Ok(()),
                Err(observed) => current = observed,
            }
        }
    }

    /// Charge one use of data that the file can refer to many times.
    ///
    /// A spreadsheet shared string or a DOCX relationship is unpacked once but
    /// repeated at every reference, so these uses have their own total with the
    /// unpacked-byte cap.
    ///
    /// # Errors
    ///
    /// Returns [`Error::UnpackedLimitExceeded`] once the total exceeds the cap.
    pub(crate) fn record_referenced_bytes(&self, bytes: usize) -> Result<()> {
        let before = self.referenced_bytes.fetch_add(bytes, Ordering::Relaxed);
        if before.saturating_add(bytes) > self.max_unpacked_bytes {
            return Err(Error::UnpackedLimitExceeded {
                limit: self.max_unpacked_bytes,
            });
        }
        Ok(())
    }

    /// Charge one archive entry against the cumulative entry-count budget.
    ///
    /// # Errors
    ///
    /// Returns [`Error::ArchiveEntryLimitExceeded`] if the entry count exceeds `max_entries`.
    pub fn record_archive_entry(&self) -> Result<()> {
        let mut current = self.entries_seen.load(Ordering::Relaxed);
        loop {
            let next = match current.checked_add(1) {
                Some(sum) if sum <= self.max_entries => sum,
                _ => {
                    return Err(Error::ArchiveEntryLimitExceeded {
                        limit: self.max_entries,
                    });
                }
            };
            match self.entries_seen.compare_exchange_weak(
                current,
                next,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => return Ok(()),
                Err(observed) => current = observed,
            }
        }
    }

    /// Verify that an archive member's compression ratio is within bounds.
    ///
    /// Small members up to `ratio_grace_bytes` are exempt so highly compressible
    /// tiny files (such as blank XML templates) do not trip false positives.
    ///
    /// # Errors
    ///
    /// Returns [`Error::CompressionRatioExceeded`] when `uncompressed > ratio_grace_bytes`
    /// and the ratio exceeds `max_compression_ratio`.
    pub fn check_compression_ratio(&self, compressed: u64, uncompressed: u64) -> Result<()> {
        if uncompressed > 0 && compressed == 0 {
            return Err(Error::CompressionRatioExceeded {
                ratio: f64::INFINITY,
                limit: self.max_compression_ratio,
            });
        }
        let grace = u64::try_from(self.ratio_grace_bytes).unwrap_or(u64::MAX);
        if uncompressed <= grace {
            return Ok(());
        }
        #[expect(
            clippy::cast_precision_loss,
            reason = "compression ratio comparison only needs approximate floating-point precision"
        )]
        let ratio = (uncompressed as f64) / (compressed as f64);
        if ratio > self.max_compression_ratio {
            return Err(Error::CompressionRatioExceeded {
                ratio,
                limit: self.max_compression_ratio,
            });
        }
        Ok(())
    }
}

/// Execution context passed through [`crate::Converter::convert_with_context`] and
/// recursive sub-conversions.
///
/// Shares a single [`ResourceTracker`] across nested calls while tracking the
/// current recursion depth and holding a handle to the owning [`MarkItFast`]
/// dispatcher.
pub struct ConversionContext<'a> {
    options: &'a ConversionOptions,
    tracker: &'a ResourceTracker,
    depth: u32,
    dispatcher: Option<&'a MarkItFast>,
}

impl<'a> ConversionContext<'a> {
    /// Construct a context backed by an options reference, tracker, and optional dispatcher.
    pub fn new(
        options: &'a ConversionOptions,
        tracker: &'a ResourceTracker,
        dispatcher: Option<&'a MarkItFast>,
    ) -> Self {
        Self {
            options,
            tracker,
            depth: 0,
            dispatcher,
        }
    }

    /// Active conversion options.
    pub fn options(&self) -> &'a ConversionOptions {
        self.options
    }

    /// Shared cumulative resource tracker.
    pub fn tracker(&self) -> &'a ResourceTracker {
        self.tracker
    }

    /// Current archive/container nesting depth (0 at top level).
    pub fn depth(&self) -> u32 {
        self.depth
    }

    /// Check whether the conversion deadline has elapsed.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Timeout`] if the deadline has passed.
    pub fn check_timeout(&self) -> Result<()> {
        self.tracker.check_timeout()
    }

    /// Return a child context one nesting level deeper, sharing the same budgets.
    ///
    /// # Errors
    ///
    /// Returns [`Error::NestingDepthExceeded`] if the new depth exceeds the effective limit.
    pub fn descend(&self) -> Result<Self> {
        let next_depth = self.depth.saturating_add(1);
        if next_depth > self.tracker.max_nesting_depth {
            return Err(Error::NestingDepthExceeded {
                limit: self.tracker.max_nesting_depth,
            });
        }
        Ok(Self {
            options: self.options,
            tracker: self.tracker,
            depth: next_depth,
            dispatcher: self.dispatcher,
        })
    }

    /// Convert nested bytes (for example, a member inside a ZIP or EPUB) using the
    /// owning [`MarkItFast`] dispatcher while preserving cumulative resource budgets.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Conversion`] if no dispatcher is attached, or propagates
    /// the error from the nested conversion.
    pub fn convert_nested(
        &self,
        bytes: &[u8],
        info: &StreamInfo,
    ) -> Result<DocumentConverterResult> {
        self.check_timeout()?;
        let Some(dispatcher) = self.dispatcher else {
            return Err(Error::Conversion(
                "nested conversion requires a MarkItFast dispatcher".into(),
            ));
        };
        dispatcher.convert_bytes_in_context(bytes, info, self)
    }
}

/// Read all bytes from `reader`, enforcing `max_bytes` while reading.
///
/// Never buffers more than `max_bytes` bytes into memory.
///
/// # Errors
///
/// Returns [`Error::InputTooLarge`] if `reader` yields more than `max_bytes` bytes,
/// or [`Error::Io`] on read failure.
pub fn read_bounded(reader: impl Read, max_bytes: usize) -> Result<Vec<u8>> {
    read_bounded_with_deadline(reader, max_bytes, None, None, None)
}

/// Read all bytes from `reader` with a hard byte cap, optional initial capacity hint,
/// and optional wall-clock deadline.
pub(crate) fn read_bounded_with_deadline(
    reader: impl Read,
    max_bytes: usize,
    size_hint: Option<u64>,
    deadline: Option<Instant>,
    timeout: Option<Duration>,
) -> Result<Vec<u8>> {
    let initial_cap = size_hint
        .and_then(|s| usize::try_from(s).ok())
        .unwrap_or(0)
        .min(max_bytes)
        .min(MAX_INITIAL_CAPACITY);
    let mut out = Vec::with_capacity(initial_cap);

    let take_limit = u64::try_from(max_bytes)
        .unwrap_or(u64::MAX)
        .saturating_add(1);
    let mut limited = reader.take(take_limit);
    let mut chunk = [0u8; READ_CHUNK_BYTES];

    loop {
        if let (Some(dl), Some(limit)) = (deadline, timeout)
            && Instant::now() >= dl
        {
            return Err(Error::Timeout { limit });
        }

        let n = limited.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        let next_len = out.len().saturating_add(n);
        if next_len > max_bytes {
            return Err(Error::InputTooLarge { limit: max_bytes });
        }
        if let Some(slice) = chunk.get(..n) {
            out.extend_from_slice(slice);
        }
    }

    Ok(out)
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    #[test]
    fn read_bounded_accepts_exact_limit() {
        let data = vec![b'a'; 128];
        let out = read_bounded(Cursor::new(&data), 128).unwrap();
        assert_eq!(out.len(), 128);
    }

    #[test]
    fn read_bounded_rejects_one_byte_over_limit() {
        let data = vec![b'a'; 129];
        let err = read_bounded(Cursor::new(&data), 128).unwrap_err();
        assert!(matches!(err, Error::InputTooLarge { limit: 128 }));
    }

    #[test]
    fn tracker_enforces_cumulative_unpacked_bytes() {
        let opts = ConversionOptions {
            max_unpacked_bytes: 100,
            ..Default::default()
        };
        let tracker = ResourceTracker::from_options(&opts);
        tracker.record_unpacked_bytes(60).unwrap();
        assert_eq!(tracker.remaining_unpacked_bytes(), 40);
        tracker.record_unpacked_bytes(40).unwrap();
        let err = tracker.record_unpacked_bytes(1).unwrap_err();
        assert!(matches!(err, Error::UnpackedLimitExceeded { limit: 100 }));
    }

    #[test]
    fn tracker_enforces_nesting_depth() {
        // Default effective depth matches MarkItDown v0.1.10 ArchiveLimits (16).
        let default_opts = ConversionOptions::default();
        assert_eq!(default_opts.effective_max_nesting_depth(), 16);
        let default_tracker = ResourceTracker::from_options(&default_opts);
        let mut ctx = ConversionContext::new(&default_opts, &default_tracker, None);
        for level in 1..=16 {
            ctx = ctx.descend().unwrap();
            assert_eq!(ctx.depth(), level);
        }
        let err = ctx.descend().err().unwrap();
        assert!(matches!(err, Error::NestingDepthExceeded { limit: 16 }));

        // Raising archive_limits.max_depth alone is not silently clamped.
        let mut raised = ConversionOptions::default();
        raised.archive_limits.max_depth = 20;
        assert_eq!(raised.effective_max_nesting_depth(), 20);

        // Tightening legacy max_nesting_depth is respected.
        let opts = ConversionOptions {
            max_nesting_depth: 2,
            ..Default::default()
        };
        let tracker = ResourceTracker::from_options(&opts);
        let ctx0 = ConversionContext::new(&opts, &tracker, None);
        let ctx1 = ctx0.descend().unwrap();
        assert_eq!(ctx1.depth(), 1);
        let ctx2 = ctx1.descend().unwrap();
        assert_eq!(ctx2.depth(), 2);
        let err = ctx2.descend().err().unwrap();
        assert!(matches!(err, Error::NestingDepthExceeded { limit: 2 }));
    }

    #[test]
    fn tracker_enforces_compression_ratio_after_grace_bytes() {
        let mut opts = ConversionOptions::default();
        opts.archive_limits.ratio_grace_bytes = 100;
        opts.archive_limits.max_compression_ratio = 10.0;
        let tracker = ResourceTracker::from_options(&opts);
        // Within grace threshold: allowed even with huge ratio (as long as compressed > 0).
        tracker.check_compression_ratio(1, 100).unwrap();
        // Empty member with zero compressed bytes is allowed.
        tracker.check_compression_ratio(0, 0).unwrap();
        // Non-empty member claiming zero compressed bytes is always rejected.
        let zero_err = tracker.check_compression_ratio(0, 1).unwrap_err();
        assert!(matches!(zero_err, Error::CompressionRatioExceeded { .. }));
        // Above grace threshold and ratio 11x > 10x: rejected.
        let err = tracker.check_compression_ratio(10, 110).unwrap_err();
        assert!(matches!(err, Error::CompressionRatioExceeded { .. }));
    }

    #[test]
    fn tracker_enforces_timeout() {
        let opts = ConversionOptions {
            timeout: Some(Duration::ZERO),
            ..Default::default()
        };
        let tracker = ResourceTracker::from_options(&opts);
        let err = tracker.check_timeout().unwrap_err();
        assert!(matches!(err, Error::Timeout { .. }));
    }
}
