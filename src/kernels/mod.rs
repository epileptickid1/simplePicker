//! Raw byte work, written in `asm!` for processors with AVX2.

mod avx2;
#[cfg(test)]
pub mod plain;
#[cfg(test)]
mod tests;

/// Everything else here may be used only if this is true, `main` checks it.
pub fn supported() -> bool {
    is_x86_feature_detected!("avx2")
}

pub fn find_byte(hay: &[u8], needle: u8) -> Option<usize> {
    // SAFETY: the program does not go on without AVX2.
    unsafe { avx2::find_byte(hay, needle) }
}

/// `needle` must not be empty.
pub fn find_substr(hay: &[u8], needle: &[u8]) -> Option<usize> {
    // SAFETY: the program does not go on without AVX2.
    unsafe { avx2::find_substr(hay, needle) }
}

pub fn is_ascii(text: &[u8]) -> bool {
    // SAFETY: the program does not go on without AVX2.
    unsafe { avx2::is_ascii(text) }
}

/// Latin letters to lower case.
pub fn lower_ascii(text: &mut [u8]) {
    // SAFETY: the program does not go on without AVX2.
    unsafe { avx2::lower_ascii(text) }
}

/// Latin and Cyrillic letters of UTF-8 text to lower case, `ё` becomes `е`.
/// Every letter keeps its length in bytes.
pub fn lower_cyrillic(text: &mut [u8]) {
    // SAFETY: the program does not go on without AVX2.
    unsafe { avx2::lower_cyrillic(text) }
}
