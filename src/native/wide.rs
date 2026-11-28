//! Port of `src/native/wide.ts`: UTF-16 strings for Win32 (`encodeWide` / `decodeWide`).

use windows::core::PCWSTR;

/// `encodeWide`: `value` as UTF-16 with a terminating NUL.
pub fn encode_wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

/// A `PCWSTR` into a buffer from `encode_wide` (valid while the buffer lives).
pub fn pcwstr(buffer: &[u16]) -> PCWSTR {
    PCWSTR(buffer.as_ptr())
}

/// `decodeWide`: UTF-16 units up to the first NUL (or all of them), lossy on lone surrogates.
pub fn decode_wide(units: &[u16]) -> String {
    let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
    String::from_utf16_lossy(&units[..end])
}

/// `decodeWide` over bytes: UTF-16LE `bytes` (a trailing odd byte is dropped).
pub fn decode_wide_bytes(bytes: &[u8]) -> String {
    decode_wide(&utf16le_units(bytes))
}

/// UTF-16LE bytes as code units (a trailing odd byte is dropped).
pub fn utf16le_units(bytes: &[u8]) -> Vec<u16> {
    bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let w = encode_wide("Zażółć ✓");
        assert_eq!(*w.last().unwrap(), 0);
        assert_eq!(decode_wide(&w), "Zażółć ✓");
        let bytes: Vec<u8> = w.iter().flat_map(|u| u.to_le_bytes()).collect();
        assert_eq!(decode_wide_bytes(&bytes), "Zażółć ✓");
    }
}
