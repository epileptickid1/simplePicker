//! Raw byte work: AVX2 `asm!` when the processor has it, SSE2 on older x86-64 CPUs (such as
//! Pentium/Celeron without AVX2), and plain Rust elsewhere.

#[cfg(target_arch = "x86_64")]
mod avx2;
pub mod plain;
#[cfg(target_arch = "x86_64")]
pub(crate) mod sse2;
#[cfg(test)]
mod tests;

/// Whether the fast AVX2 kernels are used on this processor.
#[allow(dead_code)]
pub fn has_avx2() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        is_x86_feature_detected!("avx2")
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        false
    }
}

pub fn find_byte(hay: &[u8], needle: u8) -> Option<usize> {
    #[cfg(target_arch = "x86_64")]
    {
        if is_x86_feature_detected!("avx2") {
            // SAFETY: AVX2 was just checked.
            return unsafe { avx2::find_byte(hay, needle) };
        }
        sse2::find_byte(hay, needle)
    }
    #[cfg(not(target_arch = "x86_64"))]
    plain::find_byte(hay, needle)
}

/// `needle` must not be empty.
pub fn find_substr(hay: &[u8], needle: &[u8]) -> Option<usize> {
    #[cfg(target_arch = "x86_64")]
    {
        if is_x86_feature_detected!("avx2") {
            // SAFETY: AVX2 was just checked.
            return unsafe { avx2::find_substr(hay, needle) };
        }
        sse2::find_substr(hay, needle)
    }
    #[cfg(not(target_arch = "x86_64"))]
    plain::find_substr(hay, needle)
}

pub fn is_ascii(text: &[u8]) -> bool {
    #[cfg(target_arch = "x86_64")]
    if is_x86_feature_detected!("avx2") {
        // SAFETY: AVX2 was just checked.
        return unsafe { avx2::is_ascii(text) };
    }
    plain::is_ascii(text)
}

/// Latin letters to lower case.
pub fn lower_ascii(text: &mut [u8]) {
    #[cfg(target_arch = "x86_64")]
    {
        if is_x86_feature_detected!("avx2") {
            // SAFETY: AVX2 was just checked.
            return unsafe { avx2::lower_ascii(text) };
        }
        sse2::lower_ascii(text);
    }
    #[cfg(not(target_arch = "x86_64"))]
    plain::lower_ascii(text);
}

/// Latin and Cyrillic letters of UTF-8 text to lower case, `ё` becomes `е`.
/// Every letter keeps its length in bytes.
pub fn lower_cyrillic(text: &mut [u8]) {
    #[cfg(target_arch = "x86_64")]
    if is_x86_feature_detected!("avx2") {
        // SAFETY: AVX2 was just checked.
        return unsafe { avx2::lower_cyrillic(text) };
    }
    plain::lower_cyrillic(text);
}
