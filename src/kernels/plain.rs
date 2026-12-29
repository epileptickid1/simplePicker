//! The kernels in plain Rust, one byte after another. Tests and measurements compare with them.

#[allow(dead_code)]
pub fn find_byte(hay: &[u8], needle: u8) -> Option<usize> {
    hay.iter().position(|&b| b == needle)
}

#[allow(dead_code)]
pub fn find_substr(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len())
        .position(|w| w[0] == needle[0] && w == needle)
}

pub fn is_ascii(text: &[u8]) -> bool {
    text.is_ascii()
}

#[allow(dead_code)]
pub fn lower_ascii(text: &mut [u8]) {
    text.make_ascii_lowercase();
}

pub fn lower_cyrillic(text: &mut [u8]) {
    lower_ascii(text);
    for i in 1..text.len() {
        let lower = match [text[i - 1], text[i]] {
            [0xD0, 0x81] | [0xD1, 0x91] => [0xD0, 0xB5], // Ё ё
            [0xD0, b @ 0x80..=0x8F] => [0xD1, b + 0x10], // Ѐ..Џ, with Є І Ї among them
            [0xD0, b @ 0x90..=0x9F] => [0xD0, b + 0x20], // А..П
            [0xD0, b @ 0xA0..=0xAF] => [0xD1, b - 0x20], // Р..Я
            [0xD2, 0x90] => [0xD2, 0x91],                // Ґ
            _ => continue,
        };
        text[i - 1..=i].copy_from_slice(&lower);
    }
}
