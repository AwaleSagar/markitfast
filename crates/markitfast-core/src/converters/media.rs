//! Metadata helpers shared by the audio and image converters.

/// Strip the NUL padding and surrounding whitespace of a tag value.
pub(super) fn clean_text(raw: &str) -> String {
    raw.trim_matches('\0').trim().to_string()
}

/// Keep the first non-empty value found for a metadata field.
pub(super) fn set_if_none(slot: &mut Option<String>, val: String) {
    if slot.is_none() && !val.is_empty() {
        *slot = Some(val);
    }
}

/// The `N` bytes starting at `offset`, or `None` when the input is too short.
pub(super) fn read_array<const N: usize>(bytes: &[u8], offset: usize) -> Option<[u8; N]> {
    bytes.get(offset..)?.first_chunk().copied()
}

pub(super) fn read_u16_le(bytes: &[u8], offset: usize) -> Option<u16> {
    read_array(bytes, offset).map(u16::from_le_bytes)
}

pub(super) fn read_u32_le(bytes: &[u8], offset: usize) -> Option<u32> {
    read_array(bytes, offset).map(u32::from_le_bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_reject_short_input_and_out_of_range_offsets() {
        let bytes = [1, 2, 3, 4, 5];
        assert_eq!(read_u16_le(&bytes, 3), Some(0x0504));
        assert_eq!(read_u32_le(&bytes, 1), Some(0x0504_0302));
        assert_eq!(read_u16_le(&bytes, 4), None);
        assert_eq!(read_u32_le(&bytes, 2), None);
        assert_eq!(read_u16_le(&bytes, 6), None);
        assert_eq!(read_u32_le(&bytes, usize::MAX), None);
    }

    #[test]
    fn first_non_empty_cleaned_value_wins() {
        let mut slot = None;
        set_if_none(&mut slot, clean_text(" \0"));
        assert_eq!(slot, None);
        set_if_none(&mut slot, clean_text("\0 first \0"));
        set_if_none(&mut slot, clean_text("second"));
        assert_eq!(slot.as_deref(), Some("first"));
    }
}
