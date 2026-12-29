//! Baseline x86-64 SIMD kernels using SSE2 (present on every x86-64 processor, including older
//! Pentium/Celeron CPUs without AVX2).

use std::arch::x86_64::{
    __m128i, _mm_add_epi8, _mm_and_si128, _mm_cmpeq_epi8, _mm_cmpgt_epi8, _mm_loadu_si128,
    _mm_movemask_epi8, _mm_or_si128, _mm_set1_epi8, _mm_storeu_si128,
};
use std::ops::Range;

const BLOCK: usize = 16;

#[inline]
fn block_of(byte: u8) -> __m128i {
    // SAFETY: SSE2 is guaranteed on x86_64.
    unsafe { _mm_set1_epi8(byte.cast_signed()) }
}

pub fn find_byte(hay: &[u8], needle: u8) -> Option<usize> {
    if hay.len() < BLOCK {
        return hay.iter().position(|&b| b == needle);
    }
    let Range { start, end } = hay.as_ptr_range();
    let needle = block_of(needle);
    let mut at = start;
    // SAFETY: four blocks are read only when `end - at >= 64`, one block from at most `end - 16`.
    unsafe {
        if hay.len() >= BLOCK * 4 {
            let last_four = end.sub(BLOCK * 4);
            while at <= last_four {
                let a = _mm_cmpeq_epi8(needle, _mm_loadu_si128(at.cast()));
                let b = _mm_cmpeq_epi8(needle, _mm_loadu_si128(at.add(16).cast()));
                let c = _mm_cmpeq_epi8(needle, _mm_loadu_si128(at.add(32).cast()));
                let d = _mm_cmpeq_epi8(needle, _mm_loadu_si128(at.add(48).cast()));
                let any = _mm_or_si128(_mm_or_si128(a, b), _mm_or_si128(c, d));
                if _mm_movemask_epi8(any) != 0 {
                    break;
                }
                at = at.add(BLOCK * 4);
            }
        }
        let last = end.sub(BLOCK);
        while at < end {
            if at > last {
                at = last;
            }
            let eq = _mm_cmpeq_epi8(needle, _mm_loadu_si128(at.cast()));
            let mask = _mm_movemask_epi8(eq) as u32;
            if mask != 0 {
                return Some(at.addr() - start.addr() + mask.trailing_zeros() as usize);
            }
            if at == last {
                break;
            }
            at = at.add(BLOCK);
        }
    }
    None
}

/// `needle` must not be empty.
pub fn find_substr(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if hay.len() < needle.len() {
        return None;
    }
    // Same heuristic as `avx2::find_substr`: avoid quotes and leading Cyrillic bytes.
    let telling = |&b: &u8| b != b'"' && b < 0xC0;
    let first = needle.iter().position(telling).unwrap_or(0);
    let last = needle.iter().rposition(telling).unwrap_or(first);
    let (first_byte, last_byte) = (needle[first], needle[last]);
    let count = hay.len() - needle.len() + 1;
    if count < BLOCK {
        return hay
            .windows(needle.len())
            .position(|w| w[first] == first_byte && w[last] == last_byte && w == needle);
    }
    let start = hay.as_ptr();
    let v_first = block_of(first_byte);
    let v_last = block_of(last_byte);
    // SAFETY: `count >= 16`, so `at <= last_block` implies `at + 15 + max(first, last) < hay.len()`.
    unsafe {
        let end = start.add(count);
        let last_block = end.sub(BLOCK);
        let mut at = start;
        loop {
            let a = _mm_cmpeq_epi8(v_first, _mm_loadu_si128(at.add(first).cast()));
            let b = _mm_cmpeq_epi8(v_last, _mm_loadu_si128(at.add(last).cast()));
            let mut mask = _mm_movemask_epi8(_mm_and_si128(a, b)) as u32;
            while mask != 0 {
                let bit = mask.trailing_zeros() as usize;
                let pos = at.addr() - start.addr() + bit;
                if hay.get_unchecked(pos..pos + needle.len()) == needle {
                    return Some(pos);
                }
                mask &= mask - 1;
            }
            if at == last_block {
                return None;
            }
            at = at.add(BLOCK);
            if at > last_block {
                at = last_block;
            }
        }
    }
}

pub fn lower_ascii(text: &mut [u8]) {
    if text.len() < BLOCK {
        return text.make_ascii_lowercase();
    }
    let Range { start, end } = text.as_mut_ptr_range();
    // Same signed-range trick as `avx2::lower_ascii`: `A..=Z` shifted by `0x7F - b'Z'` becomes the
    // top of signed i8 (`> b'A' - 1 + shift`).
    let shift = 0x7F - b'Z';
    let v_shift = block_of(shift);
    let v_below_a = block_of(b'A' - 1 + shift);
    let v_bit = block_of(b'a' - b'A');
    // SAFETY: `text.len() >= 16`, so `at <= last` reads/writes strictly within `start..end`.
    unsafe {
        let last = end.sub(BLOCK);
        let tail = _mm_loadu_si128(last.cast());
        let mut at = start;
        while at < last {
            let block = _mm_loadu_si128(at.cast());
            let capital = _mm_cmpgt_epi8(_mm_add_epi8(block, v_shift), v_below_a);
            let lowered = _mm_or_si128(block, _mm_and_si128(capital, v_bit));
            _mm_storeu_si128(at.cast(), lowered);
            at = at.add(BLOCK);
        }
        let capital = _mm_cmpgt_epi8(_mm_add_epi8(tail, v_shift), v_below_a);
        let lowered = _mm_or_si128(tail, _mm_and_si128(capital, v_bit));
        _mm_storeu_si128(last.cast(), lowered);
    }
}
