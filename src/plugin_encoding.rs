use std::ffi::c_char;

pub(crate) fn decode_ansi(value: &[u8]) -> String {
    let end = value
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(value.len());
    String::from_utf8_lossy(&value[..end]).into_owned()
}

pub(crate) fn decode_c_chars(value: &[c_char]) -> String {
    let bytes = unsafe { std::slice::from_raw_parts(value.as_ptr().cast::<u8>(), value.len()) };
    decode_ansi(bytes)
}

pub(crate) unsafe fn decode_ansi_ptr(pointer: *const c_char, length: usize) -> String {
    let bytes = unsafe { std::slice::from_raw_parts(pointer.cast::<u8>(), length) };
    decode_ansi(bytes)
}

pub(crate) fn decode_wide(value: &[u16]) -> String {
    let end = value
        .iter()
        .position(|value| *value == 0)
        .unwrap_or(value.len());
    String::from_utf16_lossy(&value[..end])
}

pub(crate) unsafe fn decode_wide_ptr(pointer: *const u16, length: usize) -> String {
    let values = unsafe { std::slice::from_raw_parts(pointer, length) };
    decode_wide(values)
}

pub(crate) fn encode_wide(
    value: &str,
    max_units: Option<usize>,
    too_long_error: &'static str,
) -> Result<Vec<u16>, String> {
    let encoded = value
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect::<Vec<_>>();
    if max_units.is_some_and(|max| encoded.len() > max) {
        return Err(too_long_error.to_owned());
    }
    Ok(encoded)
}
