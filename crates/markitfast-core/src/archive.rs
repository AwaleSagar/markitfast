//! Bounded ZIP archive reading with ZIP-bomb, codec, entry-count, and depth defenses.
//!
//! All archive-based converters (ZIP, DOCX, PPTX, XLSX, EPUB) should read archive
//! entries through [`open_zip_archive`] and [`BoundedZipArchive`] so cumulative
//! unpacked-byte, entry-count, compression-ratio, nesting-depth, and timeout budgets
//! are enforced consistently without trusting untrusted archive headers.

use std::io::{Cursor, Read, Seek};

use zip::read::ZipFile;
use zip::{CompressionMethod, ZipArchive};

use crate::limits::ConversionContext;
use crate::{Error, Result};

/// Chunk size (64 KiB) used when reading archive entries.
const ENTRY_CHUNK_BYTES: usize = 64 * 1024;
/// Upper bound on any upfront buffer pre-allocation derived from untrusted ZIP headers.
const MAX_ENTRY_INITIAL_CAPACITY: usize = 256 * 1024;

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

    /// Collect all entry names in central-directory order.
    pub fn entry_names(&self) -> Vec<String> {
        self.inner.file_names().map(str::to_string).collect()
    }

    /// Find the index of an entry matching `target` ASCII case-insensitively
    /// (treating `/` and `\` equivalently).
    ///
    /// Useful for repairing OOXML archives whose local/central headers differ in casing.
    pub fn find_entry_index_case_insensitive(&self, target: &str) -> Option<usize> {
        let normalized_target = normalize_lookup_path(target);
        for (idx, name) in self.inner.file_names().enumerate() {
            if normalize_lookup_path(name) == normalized_target {
                return Some(idx);
            }
        }
        None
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
        let name = entry.name().to_string();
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
    if inner.len() > max_entries {
        return Err(Error::ArchiveEntryLimitExceeded { limit: max_entries });
    }
    let already_seen = child_ctx.tracker().entries_seen();
    if already_seen.saturating_add(inner.len()) > max_entries {
        return Err(Error::ArchiveEntryLimitExceeded { limit: max_entries });
    }

    Ok((BoundedZipArchive { inner }, child_ctx))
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

    let max_member = tracker.max_member_bytes();
    let remaining_total = tracker.remaining_unpacked_bytes();
    let declared_size = entry.size();
    let compressed_size = entry.compressed_size();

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
        if let Some(slice) = chunk.get(..n) {
            out.extend_from_slice(slice);
        }
    }

    Ok(out)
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
