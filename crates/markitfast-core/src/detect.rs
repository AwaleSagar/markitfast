use crate::StreamInfo;

/// Fill in the format from magic bytes when the caller gave no extension.
///
/// Only a few signatures are recognised so far. ZIP-based Office formats
/// (DOCX, PPTX, XLSX, EPUB) need a look inside the archive; that arrives
/// with those converters.
pub fn detect(bytes: &[u8], info: &StreamInfo) -> StreamInfo {
    let mut info = info.clone();
    if info.extension.is_some() {
        return info;
    }
    let ext = if bytes.starts_with(b"%PDF-") {
        Some(".pdf")
    } else if bytes.starts_with(b"PK\x03\x04") {
        Some(".zip")
    } else if bytes.starts_with(&[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1]) {
        // OLE compound file: legacy .doc / .xls / .ppt / Outlook .msg
        Some(".ole")
    } else if bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
        Some(".png")
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some(".jpg")
    } else if std::str::from_utf8(bytes).is_ok() {
        Some(".txt")
    } else {
        None
    };
    info.extension = ext.map(str::to_string);
    info
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_given_extension() {
        let info = StreamInfo::with_extension("csv");
        assert_eq!(
            detect(b"%PDF-1.7", &info).extension.as_deref(),
            Some(".csv")
        );
    }

    #[test]
    fn detects_pdf_and_text() {
        let none = StreamInfo::default();
        assert_eq!(
            detect(b"%PDF-1.7", &none).extension.as_deref(),
            Some(".pdf")
        );
        assert_eq!(detect(b"hello", &none).extension.as_deref(), Some(".txt"));
    }
}
