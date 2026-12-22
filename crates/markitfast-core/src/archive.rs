//! Bounded ZIP archive reading with ZIP-bomb, codec, entry-count, and depth defenses.
//!
//! All archive-based converters (ZIP, DOCX, PPTX, XLSX, EPUB) should read archive
//! entries through [`open_zip_archive`] and [`BoundedZipArchive`] so cumulative
//! unpacked-byte, entry-count, compression-ratio, nesting-depth, and timeout budgets
//! are enforced consistently without trusting untrusted archive headers.

use std::collections::HashMap;
use std::io::{Cursor, Read, Seek};
use std::sync::OnceLock;

use flate2::read::DeflateDecoder;
use zip::read::ZipFile;
use zip::{CompressionMethod, ZipArchive};

use crate::limits::ConversionContext;
use crate::{Error, Result};

/// Chunk size (64 KiB) used when reading archive entries.
const ENTRY_CHUNK_BYTES: usize = 64 * 1024;
/// Upper bound on any upfront buffer pre-allocation derived from untrusted ZIP headers.
const MAX_ENTRY_INITIAL_CAPACITY: usize = 256 * 1024;

/// Maximum EOCD search tail window (22-byte EOCD + 65535-byte max comment).
const MAX_EOCD_TAIL_BYTES: usize = 22 + 65_535;
/// ZIP End of Central Directory signature (`PK\x05\x06`).
const EOCD_SIGNATURE: [u8; 4] = [0x50, 0x4B, 0x05, 0x06];
/// ZIP Central Directory File Header signature (`PK\x01\x02`).
const CDFH_SIGNATURE: [u8; 4] = [0x50, 0x4B, 0x01, 0x02];
/// ZIP Local File Header signature (`PK\x03\x04`).
const LFH_SIGNATURE: [u8; 4] = [0x50, 0x4B, 0x03, 0x04];

/// Data read from a single ZIP archive entry.
#[derive(Debug, Clone)]
pub struct ZipEntryData {
    /// Raw entry name as stored in the archive.
    pub name: String,
    /// Whether the entry is a directory.
    pub is_dir: bool,
    /// Uncompressed entry bytes (empty for directories).
    pub bytes: Vec<u8>,
}

/// A ZIP archive wrapper that enforces [`crate::ArchiveLimits`] and cumulative
/// [`ConversionContext`] budgets on every read.
pub struct BoundedZipArchive<R: Read + Seek> {
    inner: ZipArchive<R>,
    case_insensitive_index: OnceLock<HashMap<String, usize>>,
}

impl<R: Read + Seek> BoundedZipArchive<R> {
    /// Number of entries declared in the ZIP central directory.
    pub fn len(&self) -> usize {
        self.inner.len()
    }

    /// Returns `true` if the archive contains zero entries.
    pub fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }

    /// Collect all decodable entry names in central-directory order.
    pub fn entry_names(&self) -> Vec<String> {
        self.inner
            .file_names()
            .filter_map(|name| name.ok().map(|s| s.into_owned()))
            .collect()
    }

    /// Find the index of an entry matching `target` ASCII case-insensitively
    /// (treating `/` and `\` equivalently).
    ///
    /// Useful for repairing OOXML archives whose local/central headers differ in casing.
    pub fn find_entry_index_case_insensitive(&self, target: &str) -> Option<usize> {
        let index = self.case_insensitive_index.get_or_init(|| {
            let mut map = HashMap::with_capacity(self.inner.len());
            for (idx, name) in self.inner.file_names().enumerate() {
                if let Ok(path) = name {
                    map.entry(normalize_lookup_path(&path)).or_insert(idx);
                }
            }
            map
        });
        let normalized_target = normalize_lookup_path(target);
        index.get(&normalized_target).copied()
    }

    /// Validate an entry by central-directory `index` against all limits in `ctx`
    /// without retaining the decompressed bytes in memory.
    ///
    /// Streams decompression through a fixed-size stack buffer, enforcing codec,
    /// per-member size, cumulative unpacked bytes, compression ratio, entry count,
    /// and timeout budgets identically to [`Self::read_entry_by_index`].
    ///
    /// # Errors
    ///
    /// Returns a terminal resource-limit error ([`Error::MemberSizeLimitExceeded`],
    /// [`Error::UnpackedLimitExceeded`], [`Error::ArchiveEntryLimitExceeded`],
    /// [`Error::CompressionRatioExceeded`], [`Error::UnsupportedArchiveCodec`],
    /// [`Error::Timeout`]) or [`Error::Conversion`] if the entry is corrupt.
    pub fn validate_entry_by_index(
        &mut self,
        index: usize,
        ctx: &ConversionContext<'_>,
    ) -> Result<()> {
        ctx.check_timeout()?;
        let mut entry = self
            .inner
            .by_index(index)
            .map_err(|e| map_entry_open_error(e, &format!("failed to open zip entry #{index}")))?;
        let _ = entry
            .name()
            .map_err(|e| map_entry_open_error(e, "invalid zip entry name"))?;
        if entry.is_dir() {
            ctx.tracker().record_archive_entry()?;
            return Ok(());
        }
        validate_zip_entry_bounded(&mut entry, ctx)
    }

    /// Read an entry by central-directory `index`, enforcing all limits in `ctx`.
    ///
    /// # Errors
    ///
    /// Returns a terminal resource-limit error ([`Error::MemberSizeLimitExceeded`],
    /// [`Error::UnpackedLimitExceeded`], [`Error::ArchiveEntryLimitExceeded`],
    /// [`Error::CompressionRatioExceeded`], [`Error::UnsupportedArchiveCodec`],
    /// [`Error::Timeout`]) or [`Error::Conversion`] if the entry is corrupt.
    pub fn read_entry_by_index(
        &mut self,
        index: usize,
        ctx: &ConversionContext<'_>,
    ) -> Result<ZipEntryData> {
        ctx.check_timeout()?;
        let mut entry = self
            .inner
            .by_index(index)
            .map_err(|e| map_entry_open_error(e, &format!("failed to open zip entry #{index}")))?;
        let name = entry
            .name()
            .map_err(|e| map_entry_open_error(e, "invalid zip entry name"))?
            .into_owned();
        let is_dir = entry.is_dir();
        if is_dir {
            ctx.tracker().record_archive_entry()?;
            return Ok(ZipEntryData {
                name,
                is_dir: true,
                bytes: Vec::new(),
            });
        }
        let bytes = read_zip_entry_bounded(&mut entry, ctx)?;
        Ok(ZipEntryData {
            name,
            is_dir: false,
            bytes,
        })
    }

    /// Read an entry by exact `name`, returning `Ok(None)` if not present.
    ///
    /// # Errors
    ///
    /// Returns an error if the entry violates archive safety limits or is corrupt.
    pub fn read_entry_by_name(
        &mut self,
        name: &str,
        ctx: &ConversionContext<'_>,
    ) -> Result<Option<Vec<u8>>> {
        ctx.check_timeout()?;
        match self.inner.by_name(name) {
            Ok(mut entry) => {
                if entry.is_dir() {
                    ctx.tracker().record_archive_entry()?;
                    return Ok(Some(Vec::new()));
                }
                let bytes = read_zip_entry_bounded(&mut entry, ctx)?;
                Ok(Some(bytes))
            }
            Err(zip::result::ZipError::FileNotFound) => Ok(None),
            Err(e) => Err(map_entry_open_error(
                e,
                &format!("failed to open zip entry '{name}'"),
            )),
        }
    }

    /// Read an entry by exact `name`, falling back to a case-insensitive lookup if needed.
    ///
    /// Returns `Ok(None)` if no matching entry exists.
    ///
    /// # Errors
    ///
    /// Returns an error if the entry violates archive safety limits or is corrupt.
    pub fn read_entry_by_name_case_insensitive(
        &mut self,
        name: &str,
        ctx: &ConversionContext<'_>,
    ) -> Result<Option<Vec<u8>>> {
        if let Some(bytes) = self.read_entry_by_name(name, ctx)? {
            return Ok(Some(bytes));
        }
        let Some(idx) = self.find_entry_index_case_insensitive(name) else {
            return Ok(None);
        };
        let entry = self.read_entry_by_index(idx, ctx)?;
        Ok(Some(entry.bytes))
    }
}

/// Open a ZIP archive from `bytes`, enforcing nesting depth, timeout, and entry count bounds.
///
/// Returns both the [`BoundedZipArchive`] and a child [`ConversionContext`] whose nesting
/// depth has been incremented by 1 while sharing the same cumulative [`crate::ResourceTracker`].
/// Callers should pass the returned child context to entry reads and any nested conversions.
///
/// # Errors
///
/// Returns [`Error::NestingDepthExceeded`], [`Error::ArchiveEntryLimitExceeded`],
/// [`Error::Timeout`], or [`Error::Conversion`] if the ZIP structure is invalid.
pub fn open_zip_archive<'a, 'c>(
    bytes: &'a [u8],
    ctx: &ConversionContext<'c>,
) -> Result<(BoundedZipArchive<Cursor<&'a [u8]>>, ConversionContext<'c>)> {
    ctx.check_timeout()?;
    let child_ctx = ctx.descend()?;
    let inner = ZipArchive::new(Cursor::new(bytes))
        .map_err(|e| Error::Conversion(format!("invalid zip archive: {e}")))?;

    let max_entries = child_ctx.tracker().max_entries();
    let cd_count =
        count_central_directory_entries(bytes, max_entries.saturating_add(1)).unwrap_or(0);
    let entry_count = inner.len().max(cd_count);
    check_entry_count(entry_count, &child_ctx)?;

    Ok((
        BoundedZipArchive {
            inner,
            case_insensitive_index: OnceLock::new(),
        },
        child_ctx,
    ))
}

/// A ZIP archive reader that preserves central-directory order even when an archive
/// contains duplicate entry filenames.
pub struct OrderedZipArchive<'a> {
    mode: OrderedZipMode<'a>,
}

enum OrderedZipMode<'a> {
    Standard(BoundedZipArchive<Cursor<&'a [u8]>>),
    DuplicateAware {
        bytes: &'a [u8],
        entries: Vec<CdEntry>,
    },
}

#[derive(Debug, Clone)]
struct CdEntry {
    name: String,
    is_dir: bool,
    compression_method: u16,
    compressed_size: u64,
    uncompressed_size: u64,
    local_header_offset: usize,
}

impl OrderedZipArchive<'_> {
    /// Total number of central-directory entries (including duplicate filenames).
    pub fn len(&self) -> usize {
        match &self.mode {
            OrderedZipMode::Standard(archive) => archive.len(),
            OrderedZipMode::DuplicateAware { entries, .. } => entries.len(),
        }
    }

    /// Returns `true` if the archive contains zero entries.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Read an entry by central-directory `index`, enforcing all limits in `ctx`.
    ///
    /// # Errors
    ///
    /// Returns a terminal resource-limit error or [`Error::Conversion`] if corrupt.
    pub fn read_entry_by_index(
        &mut self,
        index: usize,
        ctx: &ConversionContext<'_>,
    ) -> Result<ZipEntryData> {
        match &mut self.mode {
            OrderedZipMode::Standard(archive) => archive.read_entry_by_index(index, ctx),
            OrderedZipMode::DuplicateAware { bytes, entries } => {
                let entry = entries
                    .get(index)
                    .ok_or_else(|| Error::Conversion(format!("zip entry #{index} out of range")))?;
                read_raw_cd_entry_bounded(bytes, entry, ctx)
            }
        }
    }
}

/// Open a ZIP archive preserving exact central-directory order including duplicate
/// filenames (matching MarkItDown's `ZipConverter` iteration over `infolist()`).
///
/// # Errors
///
/// Returns [`Error::NestingDepthExceeded`], [`Error::ArchiveEntryLimitExceeded`],
/// [`Error::Timeout`], or [`Error::Conversion`] if the ZIP structure is invalid.
pub fn open_zip_ordered<'a, 'c>(
    bytes: &'a [u8],
    ctx: &ConversionContext<'c>,
) -> Result<(OrderedZipArchive<'a>, ConversionContext<'c>)> {
    ctx.check_timeout()?;
    let child_ctx = ctx.descend()?;
    let inner = ZipArchive::new(Cursor::new(bytes))
        .map_err(|e| Error::Conversion(format!("invalid zip archive: {e}")))?;

    let max_entries = child_ctx.tracker().max_entries();
    let cd_entries = scan_central_directory(bytes, max_entries.saturating_add(1));
    let cd_count = cd_entries.as_ref().map_or(0, Vec::len);
    check_entry_count(inner.len().max(cd_count), &child_ctx)?;

    let mode = match cd_entries {
        Some(entries) if entries.len() > inner.len() => {
            OrderedZipMode::DuplicateAware { bytes, entries }
        }
        _ => OrderedZipMode::Standard(BoundedZipArchive {
            inner,
            case_insensitive_index: OnceLock::new(),
        }),
    };

    Ok((OrderedZipArchive { mode }, child_ctx))
}

fn check_entry_count(entry_count: usize, ctx: &ConversionContext<'_>) -> Result<()> {
    let max_entries = ctx.tracker().max_entries();
    if entry_count > max_entries {
        return Err(Error::ArchiveEntryLimitExceeded { limit: max_entries });
    }
    let already_seen = ctx.tracker().entries_seen();
    if already_seen.saturating_add(entry_count) > max_entries {
        return Err(Error::ArchiveEntryLimitExceeded { limit: max_entries });
    }
    Ok(())
}

/// Read an already-opened [`ZipFile`] entry while enforcing every limit in `ctx`.
///
/// Never trusts the uncompressed size declared in ZIP headers alone: enforces
/// `Read::take` against the minimum of `max_member_bytes` and remaining cumulative
/// unpacked bytes, verifies compression codec (`Stored` / `Deflated` only), checks
/// compression ratio both before and during decompression, and polls the timeout.
///
/// # Errors
///
/// Returns a terminal resource-limit error or [`Error::Conversion`] on corrupt data.
pub fn read_zip_entry_bounded<R: Read>(
    entry: &mut ZipFile<'_, R>,
    ctx: &ConversionContext<'_>,
) -> Result<Vec<u8>> {
    let tracker = ctx.tracker();
    ctx.check_timeout()?;
    tracker.record_archive_entry()?;

    match entry.compression() {
        CompressionMethod::Stored | CompressionMethod::Deflated => {}
        other => {
            return Err(Error::UnsupportedArchiveCodec {
                method: format!("{other:?}"),
            });
        }
    }

    let declared_size = entry.size();
    let compressed_size = entry.compressed_size();
    read_stream_bounded(entry, declared_size, compressed_size, ctx)
}

fn validate_zip_entry_bounded<R: Read>(
    entry: &mut ZipFile<'_, R>,
    ctx: &ConversionContext<'_>,
) -> Result<()> {
    let tracker = ctx.tracker();
    ctx.check_timeout()?;
    tracker.record_archive_entry()?;

    match entry.compression() {
        CompressionMethod::Stored | CompressionMethod::Deflated => {}
        other => {
            return Err(Error::UnsupportedArchiveCodec {
                method: format!("{other:?}"),
            });
        }
    }

    let declared_size = entry.size();
    let compressed_size = entry.compressed_size();
    let max_member = tracker.max_member_bytes();
    let remaining_total = tracker.remaining_unpacked_bytes();

    if declared_size > u64::try_from(max_member).unwrap_or(u64::MAX) {
        return Err(Error::MemberSizeLimitExceeded { limit: max_member });
    }
    if declared_size > u64::try_from(remaining_total).unwrap_or(u64::MAX) {
        return Err(Error::UnpackedLimitExceeded {
            limit: tracker.max_unpacked_bytes(),
        });
    }
    tracker.check_compression_ratio(compressed_size, declared_size)?;

    let hard_cap = max_member.min(remaining_total);
    let take_limit = u64::try_from(hard_cap)
        .unwrap_or(u64::MAX)
        .saturating_add(1);
    let mut limited = entry.take(take_limit);
    let mut chunk = [0u8; ENTRY_CHUNK_BYTES];
    let mut total_read: usize = 0;

    loop {
        ctx.check_timeout()?;
        let n = limited
            .read(&mut chunk)
            .map_err(|e| Error::Conversion(format!("failed to decompress zip entry: {e}")))?;
        if n == 0 {
            break;
        }
        total_read = total_read.saturating_add(n);
        if total_read > max_member {
            return Err(Error::MemberSizeLimitExceeded { limit: max_member });
        }
        tracker.record_unpacked_bytes(n)?;
        tracker.check_compression_ratio(
            compressed_size,
            u64::try_from(total_read).unwrap_or(u64::MAX),
        )?;
    }

    if u64::try_from(total_read).unwrap_or(u64::MAX) != declared_size {
        return Err(Error::UnpackedLimitExceeded {
            limit: tracker.max_unpacked_bytes(),
        });
    }

    Ok(())
}

fn read_stream_bounded<R: Read>(
    reader: &mut R,
    declared_size: u64,
    compressed_size: u64,
    ctx: &ConversionContext<'_>,
) -> Result<Vec<u8>> {
    let tracker = ctx.tracker();
    let max_member = tracker.max_member_bytes();
    let remaining_total = tracker.remaining_unpacked_bytes();

    if declared_size > u64::try_from(max_member).unwrap_or(u64::MAX) {
        return Err(Error::MemberSizeLimitExceeded { limit: max_member });
    }
    if declared_size > u64::try_from(remaining_total).unwrap_or(u64::MAX) {
        return Err(Error::UnpackedLimitExceeded {
            limit: tracker.max_unpacked_bytes(),
        });
    }
    tracker.check_compression_ratio(compressed_size, declared_size)?;

    let hard_cap = max_member.min(remaining_total);
    let initial_cap = usize::try_from(declared_size)
        .unwrap_or(MAX_ENTRY_INITIAL_CAPACITY)
        .min(hard_cap)
        .min(MAX_ENTRY_INITIAL_CAPACITY);
    let mut out = Vec::with_capacity(initial_cap);

    let take_limit = u64::try_from(hard_cap)
        .unwrap_or(u64::MAX)
        .saturating_add(1);
    let mut limited = reader.take(take_limit);
    let mut chunk = [0u8; ENTRY_CHUNK_BYTES];
    let mut total_read: usize = 0;

    loop {
        ctx.check_timeout()?;
        let n = limited
            .read(&mut chunk)
            .map_err(|e| Error::Conversion(format!("failed to decompress zip entry: {e}")))?;
        if n == 0 {
            break;
        }
        total_read = total_read.saturating_add(n);
        if total_read > max_member {
            return Err(Error::MemberSizeLimitExceeded { limit: max_member });
        }
        tracker.record_unpacked_bytes(n)?;
        tracker.check_compression_ratio(
            compressed_size,
            u64::try_from(total_read).unwrap_or(u64::MAX),
        )?;
        if let Some(slice) = chunk.get(..n) {
            out.extend_from_slice(slice);
        }
    }

    if u64::try_from(total_read).unwrap_or(u64::MAX) != declared_size {
        return Err(Error::UnpackedLimitExceeded {
            limit: tracker.max_unpacked_bytes(),
        });
    }

    Ok(out)
}

fn read_raw_cd_entry_bounded(
    bytes: &[u8],
    entry: &CdEntry,
    ctx: &ConversionContext<'_>,
) -> Result<ZipEntryData> {
    ctx.check_timeout()?;
    ctx.tracker().record_archive_entry()?;
    if entry.is_dir {
        return Ok(ZipEntryData {
            name: entry.name.clone(),
            is_dir: true,
            bytes: Vec::new(),
        });
    }

    let method = entry.compression_method;
    if method != 0 && method != 8 {
        return Err(Error::UnsupportedArchiveCodec {
            method: format!("compression method {method}"),
        });
    }

    let lfh = bytes
        .get(entry.local_header_offset..entry.local_header_offset.saturating_add(30))
        .ok_or_else(|| Error::Conversion("truncated zip local file header".into()))?;
    if lfh.get(0..4) != Some(LFH_SIGNATURE.as_slice()) {
        return Err(Error::Conversion("invalid zip local file header".into()));
    }
    let local_name_len = usize::from(read_u16_le(lfh, 26)?);
    let local_extra_len = usize::from(read_u16_le(lfh, 28)?);
    let data_start = entry
        .local_header_offset
        .checked_add(30)
        .and_then(|v| v.checked_add(local_name_len))
        .and_then(|v| v.checked_add(local_extra_len))
        .ok_or_else(|| Error::Conversion("zip local header offset overflow".into()))?;
    let comp_len = usize::try_from(entry.compressed_size)
        .map_err(|_| Error::Conversion("zip compressed size overflow".into()))?;
    let data_end = data_start
        .checked_add(comp_len)
        .ok_or_else(|| Error::Conversion("zip member data range overflow".into()))?;
    let payload = bytes
        .get(data_start..data_end)
        .ok_or_else(|| Error::Conversion("truncated zip member payload".into()))?;

    let unpacked = if method == 0 {
        let mut cursor = Cursor::new(payload);
        read_stream_bounded(
            &mut cursor,
            entry.uncompressed_size,
            entry.compressed_size,
            ctx,
        )?
    } else {
        let mut decoder = DeflateDecoder::new(payload);
        read_stream_bounded(
            &mut decoder,
            entry.uncompressed_size,
            entry.compressed_size,
            ctx,
        )?
    };

    Ok(ZipEntryData {
        name: entry.name.clone(),
        is_dir: false,
        bytes: unpacked,
    })
}

/// Count standard (non-ZIP64) ZIP Central Directory entries without allocating.
fn count_central_directory_entries(bytes: &[u8], max_scan: usize) -> Option<usize> {
    if bytes.len() < 22 {
        return None;
    }
    let min_pos = bytes.len().saturating_sub(MAX_EOCD_TAIL_BYTES);
    let mut eocd_pos = None;
    let mut pos = bytes.len() - 22;
    loop {
        if bytes.get(pos..pos + 4) == Some(EOCD_SIGNATURE.as_slice()) {
            let comment_len = usize::from(read_u16_le(bytes, pos + 20).ok()?);
            if pos + 22 + comment_len == bytes.len() {
                eocd_pos = Some(pos);
                break;
            }
        }
        if pos == min_pos {
            break;
        }
        pos -= 1;
    }
    let eocd_pos = eocd_pos?;

    let total_entries = read_u16_le(bytes, eocd_pos + 10).ok()?;
    let cd_size = read_u32_le(bytes, eocd_pos + 12).ok()?;
    let cd_offset = read_u32_le(bytes, eocd_pos + 16).ok()?;
    if total_entries == u16::MAX || cd_size == u32::MAX || cd_offset == u32::MAX {
        return None;
    }

    let expected = usize::from(total_entries);
    if expected > max_scan {
        return Some(max_scan);
    }

    let cd_start = usize::try_from(cd_offset).ok()?;
    let cd_len = usize::try_from(cd_size).ok()?;
    let cd_end = cd_start.checked_add(cd_len)?;
    if cd_end > bytes.len() {
        return None;
    }

    let mut cursor = cd_start;
    for _ in 0..expected {
        let header = bytes.get(cursor..cursor.checked_add(46)?)?;
        if header.get(0..4) != Some(CDFH_SIGNATURE.as_slice()) {
            return None;
        }
        let compressed_size = read_u32_le(header, 20).ok()?;
        let uncompressed_size = read_u32_le(header, 24).ok()?;
        let name_len = usize::from(read_u16_le(header, 28).ok()?);
        let extra_len = usize::from(read_u16_le(header, 30).ok()?);
        let comment_len = usize::from(read_u16_le(header, 32).ok()?);
        let local_offset = read_u32_le(header, 42).ok()?;
        if compressed_size == u32::MAX || uncompressed_size == u32::MAX || local_offset == u32::MAX
        {
            return None;
        }
        cursor = cursor
            .checked_add(46)?
            .checked_add(name_len)?
            .checked_add(extra_len)?
            .checked_add(comment_len)?;
        if cursor > cd_end {
            return None;
        }
    }

    Some(expected)
}

/// Scan standard (non-ZIP64) ZIP Central Directory headers in exact archive order.
///
/// Returns `None` for ZIP64 archives or malformed directory tables so callers fall
/// back cleanly to `zip::ZipArchive`.
fn scan_central_directory(bytes: &[u8], max_scan: usize) -> Option<Vec<CdEntry>> {
    if bytes.len() < 22 {
        return None;
    }
    let min_pos = bytes.len().saturating_sub(MAX_EOCD_TAIL_BYTES);
    let mut eocd_pos = None;
    let mut pos = bytes.len() - 22;
    loop {
        if bytes.get(pos..pos + 4) == Some(EOCD_SIGNATURE.as_slice()) {
            let comment_len = usize::from(read_u16_le(bytes, pos + 20).ok()?);
            if pos + 22 + comment_len == bytes.len() {
                eocd_pos = Some(pos);
                break;
            }
        }
        if pos == min_pos {
            break;
        }
        pos -= 1;
    }
    let eocd_pos = eocd_pos?;

    let total_entries = read_u16_le(bytes, eocd_pos + 10).ok()?;
    let cd_size = read_u32_le(bytes, eocd_pos + 12).ok()?;
    let cd_offset = read_u32_le(bytes, eocd_pos + 16).ok()?;
    // Defer ZIP64 sentinel archives to ZipArchive.
    if total_entries == u16::MAX || cd_size == u32::MAX || cd_offset == u32::MAX {
        return None;
    }

    let expected = usize::from(total_entries);
    if expected > max_scan {
        // Return a sentinel vector exceeding max_entries without allocating unboundedly.
        return Some(vec![
            CdEntry {
                name: String::new(),
                is_dir: false,
                compression_method: 0,
                compressed_size: 0,
                uncompressed_size: 0,
                local_header_offset: 0,
            };
            max_scan
        ]);
    }

    let cd_start = usize::try_from(cd_offset).ok()?;
    let cd_len = usize::try_from(cd_size).ok()?;
    let cd_end = cd_start.checked_add(cd_len)?;
    if cd_end > bytes.len() {
        return None;
    }

    let mut entries = Vec::with_capacity(expected.min(1024));
    let mut cursor = cd_start;
    for _ in 0..expected {
        let header = bytes.get(cursor..cursor.checked_add(46)?)?;
        if header.get(0..4) != Some(CDFH_SIGNATURE.as_slice()) {
            return None;
        }
        let compression_method = read_u16_le(header, 10).ok()?;
        let compressed_size = read_u32_le(header, 20).ok()?;
        let uncompressed_size = read_u32_le(header, 24).ok()?;
        let name_len = usize::from(read_u16_le(header, 28).ok()?);
        let extra_len = usize::from(read_u16_le(header, 30).ok()?);
        let comment_len = usize::from(read_u16_le(header, 32).ok()?);
        let local_offset = read_u32_le(header, 42).ok()?;
        if compressed_size == u32::MAX || uncompressed_size == u32::MAX || local_offset == u32::MAX
        {
            return None;
        }

        let name_start = cursor.checked_add(46)?;
        let name_end = name_start.checked_add(name_len)?;
        let name_bytes = bytes.get(name_start..name_end)?;
        let name = String::from_utf8_lossy(name_bytes).into_owned();
        let is_dir = name.ends_with('/') || name.ends_with('\\');
        entries.push(CdEntry {
            name,
            is_dir,
            compression_method,
            compressed_size: u64::from(compressed_size),
            uncompressed_size: u64::from(uncompressed_size),
            local_header_offset: usize::try_from(local_offset).ok()?,
        });

        cursor = name_end.checked_add(extra_len)?.checked_add(comment_len)?;
        if cursor > cd_end {
            return None;
        }
    }

    Some(entries)
}

fn read_u16_le(bytes: &[u8], offset: usize) -> Result<u16> {
    let slice = bytes
        .get(offset..offset.saturating_add(2))
        .ok_or_else(|| Error::Conversion("unexpected end of zip header".into()))?;
    let arr: [u8; 2] = slice
        .try_into()
        .map_err(|_| Error::Conversion("unexpected end of zip header".into()))?;
    Ok(u16::from_le_bytes(arr))
}

fn read_u32_le(bytes: &[u8], offset: usize) -> Result<u32> {
    let slice = bytes
        .get(offset..offset.saturating_add(4))
        .ok_or_else(|| Error::Conversion("unexpected end of zip header".into()))?;
    let arr: [u8; 4] = slice
        .try_into()
        .map_err(|_| Error::Conversion("unexpected end of zip header".into()))?;
    Ok(u32::from_le_bytes(arr))
}

/// Sanitize a path inside an archive, rejecting traversal (`..`), NUL bytes, and empty paths.
///
/// Converts backslashes to forward slashes and strips leading `/` or `./` segments.
/// Returns `None` if the path attempts directory traversal or is empty.
pub fn sanitize_archive_path(raw: &str) -> Option<String> {
    if raw.contains('\0') {
        return None;
    }
    let replaced = raw.replace('\\', "/");
    let mut parts: Vec<&str> = Vec::new();
    for segment in replaced.split('/') {
        match segment {
            "" | "." => {}
            ".." => return None,
            valid => parts.push(valid),
        }
    }
    if parts.is_empty() {
        return None;
    }
    Some(parts.join("/"))
}

fn map_entry_open_error(err: zip::result::ZipError, context: &str) -> Error {
    match err {
        zip::result::ZipError::UnsupportedArchive(msg)
            if msg.to_ascii_lowercase().contains("compression") =>
        {
            Error::UnsupportedArchiveCodec {
                method: msg.to_string(),
            }
        }
        other => Error::Conversion(format!("{context}: {other}")),
    }
}

fn normalize_lookup_path(raw: &str) -> String {
    raw.replace('\\', "/")
        .trim_start_matches('/')
        .to_ascii_lowercase()
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;

    use zip::write::SimpleFileOptions;

    use super::*;
    use crate::ConversionOptions;
    use crate::limits::ResourceTracker;

    fn make_zip(entries: &[(&str, &[u8], CompressionMethod)]) -> Vec<u8> {
        let mut buf = Cursor::new(Vec::new());
        {
            let mut writer = zip::ZipWriter::new(&mut buf);
            for (name, data, method) in entries {
                let opts = SimpleFileOptions::default().compression_method(*method);
                writer.start_file(*name, opts).unwrap();
                writer.write_all(data).unwrap();
            }
            writer.finish().unwrap();
        }
        buf.into_inner()
    }

    #[test]
    fn reads_normal_zip_entries_and_tracks_unpacked_bytes() {
        let zip_bytes = make_zip(&[
            ("hello.txt", b"hello", CompressionMethod::Deflated),
            ("sub/World.txt", b"world!", CompressionMethod::Stored),
        ]);
        let opts = ConversionOptions::default();
        let tracker = ResourceTracker::from_options(&opts);
        let ctx = ConversionContext::new(&opts, &tracker, None);

        let (mut archive, child_ctx) = open_zip_archive(&zip_bytes, &ctx).unwrap();
        assert_eq!(child_ctx.depth(), 1);
        assert_eq!(archive.len(), 2);

        let a = archive
            .read_entry_by_name("hello.txt", &child_ctx)
            .unwrap()
            .unwrap();
        assert_eq!(a, b"hello");

        let b = archive
            .read_entry_by_name_case_insensitive("SUB/world.txt", &child_ctx)
            .unwrap()
            .unwrap();
        assert_eq!(b, b"world!");
        assert_eq!(tracker.unpacked_bytes(), 11);
        assert_eq!(tracker.entries_seen(), 2);
    }

    #[test]
    fn enforces_member_and_cumulative_unpacked_limits() {
        let payload = vec![b'A'; 1024];
        let zip_bytes = make_zip(&[
            ("a.txt", &payload, CompressionMethod::Deflated),
            ("b.txt", &payload, CompressionMethod::Deflated),
        ]);

        let opts = ConversionOptions {
            max_unpacked_bytes: 1500,
            ..Default::default()
        };
        let tracker = ResourceTracker::from_options(&opts);
        let ctx = ConversionContext::new(&opts, &tracker, None);
        let (mut archive, child_ctx) = open_zip_archive(&zip_bytes, &ctx).unwrap();
        archive.read_entry_by_index(0, &child_ctx).unwrap();
        let err = archive.read_entry_by_index(1, &child_ctx).unwrap_err();
        assert!(matches!(err, Error::UnpackedLimitExceeded { limit: 1500 }));
    }

    #[test]
    fn enforces_compression_ratio_bomb_defense() {
        let bomb = vec![0u8; 200_000];
        let zip_bytes = make_zip(&[("bomb.bin", &bomb, CompressionMethod::Deflated)]);

        let mut opts = ConversionOptions::default();
        opts.archive_limits.ratio_grace_bytes = 1024;
        opts.archive_limits.max_compression_ratio = 20.0;
        let tracker = ResourceTracker::from_options(&opts);
        let ctx = ConversionContext::new(&opts, &tracker, None);
        let (mut archive, child_ctx) = open_zip_archive(&zip_bytes, &ctx).unwrap();
        let err = archive.read_entry_by_index(0, &child_ctx).unwrap_err();
        assert!(matches!(err, Error::CompressionRatioExceeded { .. }));

        let tracker2 = ResourceTracker::from_options(&opts);
        let ctx2 = ConversionContext::new(&opts, &tracker2, None);
        let (mut archive2, child_ctx2) = open_zip_archive(&zip_bytes, &ctx2).unwrap();
        let err2 = archive2
            .validate_entry_by_index(0, &child_ctx2)
            .unwrap_err();
        assert!(matches!(err2, Error::CompressionRatioExceeded { .. }));
    }

    #[test]
    fn enforces_nested_archive_depth_limit() {
        let inner = make_zip(&[("leaf.txt", b"ok", CompressionMethod::Stored)]);
        let outer = make_zip(&[("inner.zip", &inner, CompressionMethod::Stored)]);

        let opts = ConversionOptions {
            max_nesting_depth: 1,
            ..Default::default()
        };
        let tracker = ResourceTracker::from_options(&opts);
        let ctx = ConversionContext::new(&opts, &tracker, None);
        let (mut outer_arc, child_ctx) = open_zip_archive(&outer, &ctx).unwrap();
        let inner_entry = outer_arc.read_entry_by_index(0, &child_ctx).unwrap();
        let err = open_zip_archive(&inner_entry.bytes, &child_ctx)
            .err()
            .unwrap();
        assert!(matches!(err, Error::NestingDepthExceeded { limit: 1 }));
    }

    #[test]
    fn sanitizes_archive_paths() {
        assert_eq!(
            sanitize_archive_path("word\\document.xml").as_deref(),
            Some("word/document.xml")
        );
        assert_eq!(
            sanitize_archive_path("/./a/b.txt").as_deref(),
            Some("a/b.txt")
        );
        assert_eq!(sanitize_archive_path("../etc/passwd"), None);
        assert_eq!(sanitize_archive_path("a/../../b"), None);
        assert_eq!(sanitize_archive_path("bad\0name"), None);
    }
}
