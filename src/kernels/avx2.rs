//! The kernels in `asm!`. They work with blocks of 32 bytes.
//!
//! The last block ends together with the text and may overlap the one before it, so nothing
//! outside of the text is read or written. Lines in the logs are longer than a block, that is
//! why shorter texts are left to plain Rust.

use std::arch::asm;
use std::arch::x86_64::{__m256i, _mm256_loadu_si256, _mm256_set1_epi8};
use std::ops::Range;

const BLOCK: usize = 32;

#[target_feature(enable = "avx2")]
fn block_of(byte: u8) -> __m256i {
    _mm256_set1_epi8(byte.cast_signed())
}

#[target_feature(enable = "avx2")]
pub fn find_byte(hay: &[u8], needle: u8) -> Option<usize> {
    if hay.len() < BLOCK {
        return hay.iter().position(|&b| b == needle);
    }
    let Range { start, end } = hay.as_ptr_range();
    let mut at = start;
    let found: u32;
    // SAFETY: four blocks are read not further than from `end - 128`, one from `end - 32`.
    unsafe {
        asm!(
            "jmp 3f",
            // Four blocks at once, until the byte is in one of them.
            "2:",
            "sub {at}, -128",
            "3:",
            "cmp {at}, {last_four}",
            "ja 4f",
            "vpcmpeqb {a}, {needle}, [{at}]",
            "vpcmpeqb {b}, {needle}, [{at} + 32]",
            "vpcmpeqb {c}, {needle}, [{at} + 64]",
            "vpcmpeqb {d}, {needle}, [{at} + 96]",
            "vpor {a}, {a}, {b}",
            "vpor {c}, {c}, {d}",
            "vpor {a}, {a}, {c}",
            "vpmovmskb {found:e}, {a}",
            "test {found:e}, {found:e}",
            "jz 2b",
            // One block at a time, to the byte or to the end.
            "4:",
            "cmp {at}, {last}",
            "cmova {at}, {last}",
            "vpcmpeqb {a}, {needle}, [{at}]",
            "vpmovmskb {found:e}, {a}",
            "test {found:e}, {found:e}",
            "jnz 5f",
            "add {at}, 32",
            "cmp {at}, {end}",
            "jb 4b",
            "5:",
            at = inout(reg) at,
            end = in(reg) end,
            last = in(reg) end.wrapping_sub(32),
            last_four = in(reg) end.wrapping_sub(128),
            found = out(reg) found,
            needle = in(ymm_reg) block_of(needle),
            a = out(ymm_reg) _,
            b = out(ymm_reg) _,
            c = out(ymm_reg) _,
            d = out(ymm_reg) _,
            options(pure, readonly, nostack),
        );
    }
    // A bit for every byte of the last block looked at.
    (found != 0).then(|| at.addr() - start.addr() + found.trailing_zeros() as usize)
}

#[target_feature(enable = "avx2")]
pub fn find_substr(hay: &[u8], needle: &[u8]) -> Option<usize> {
    // Two bytes from the ends of the needle are looked for first. Not a quote and not the first
    // half of a Cyrillic letter: logs and Russian texts are full of them.
    let telling = |&b: &u8| b != b'"' && b < 0xC0;
    let first = needle.iter().position(telling).unwrap_or(0);
    let last = needle.iter().rposition(telling).unwrap_or(first);
    let (first_byte, last_byte) = (needle[first], needle[last]);
    if hay.len() < needle.len() {
        return None;
    }
    // The positions where the needle can start.
    let count = hay.len() - needle.len() + 1;
    let start = hay.as_ptr();
    let end = start.wrapping_add(count);
    let mut at = start;
    // Fewer than 32 positions are all checked in full.
    let found: u32 = if count < BLOCK { (1 << count) - 1 } else { 0 };
    // SAFETY: a block of positions starts not further than at `end - 32`, and there are
    // `needle.len() - 1` more bytes after `end`.
    unsafe {
        asm!(
            "test {found:e}, {found:e}",
            "jnz 4f",
            // Both bytes at 32 positions at once.
            "2:",
            "vpcmpeqb {a}, {first_byte}, [{at} + {first}]",
            "vpcmpeqb {b}, {last_byte}, [{at} + {last}]",
            "vpand {a}, {a}, {b}",
            "vpmovmskb {found:e}, {a}",
            "test {found:e}, {found:e}",
            "jnz 4f",
            "3:",
            "add {at}, 32",
            "cmp {at}, {last_block}",
            "jbe 2b",
            "cmp {at}, {end}",
            "jae 7f",
            "mov {at}, {last_block}",
            "jmp 2b",
            // The whole needle, from its end, at the first of the positions found.
            "4:",
            "tzcnt {here:e}, {found:e}",
            "add {here}, {at}",
            "mov {left}, {size}",
            "5:",
            "movzx {t:e}, byte ptr [{here} + {left} - 1]",
            "cmp {t:l}, byte ptr [{needle} + {left} - 1]",
            "jne 6f",
            "dec {left}",
            "jnz 5b",
            "mov {at}, {here}",
            "jmp 7f",
            // It is not there, on to the next one.
            "6:",
            "lea {t:e}, [{found:r} - 1]",
            "and {found:e}, {t:e}",
            "jnz 4b",
            "jmp 3b",
            "7:",
            at = inout(reg) at,
            end = in(reg) end,
            last_block = in(reg) end.wrapping_sub(32),
            needle = in(reg) needle.as_ptr(),
            size = in(reg) needle.len(),
            first = in(reg) first,
            last = in(reg) last,
            found = inout(reg) found => _,
            here = out(reg) _,
            left = out(reg) _,
            t = out(reg) _,
            first_byte = in(ymm_reg) block_of(first_byte),
            last_byte = in(ymm_reg) block_of(last_byte),
            a = out(ymm_reg) _,
            b = out(ymm_reg) _,
            options(pure, readonly, nostack),
        );
    }
    (at < end).then(|| at.addr() - start.addr())
}

#[target_feature(enable = "avx2")]
pub fn is_ascii(text: &[u8]) -> bool {
    if text.len() < BLOCK {
        return text.is_ascii();
    }
    let Range { start, end } = text.as_ptr_range();
    let high_bits: u32;
    // SAFETY: four blocks are read not further than from `end - 128`, one from `end - 32`.
    unsafe {
        asm!(
            "jmp 3f",
            // Four blocks at once.
            "2:",
            "sub {at}, -128",
            "3:",
            "cmp {at}, {last_four}",
            "ja 4f",
            "vmovdqu {seen}, [{at}]",
            "vpor {seen}, {seen}, [{at} + 32]",
            "vpor {seen}, {seen}, [{at} + 64]",
            "vpor {seen}, {seen}, [{at} + 96]",
            "vpmovmskb {high_bits:e}, {seen}",
            "test {high_bits:e}, {high_bits:e}",
            "jz 2b",
            "jmp 5f",
            // The rest, one block at a time.
            "4:",
            "cmp {at}, {last}",
            "cmova {at}, {last}",
            "vpor {seen}, {seen}, [{at}]",
            "add {at}, 32",
            "cmp {at}, {end}",
            "jb 4b",
            "vpmovmskb {high_bits:e}, {seen}",
            "5:",
            at = inout(reg) start => _,
            end = in(reg) end,
            last = in(reg) end.wrapping_sub(32),
            last_four = in(reg) end.wrapping_sub(128),
            high_bits = out(reg) high_bits,
            seen = inout(ymm_reg) block_of(0) => _,
            options(pure, readonly, nostack),
        );
    }
    high_bits == 0
}

#[target_feature(enable = "avx2")]
pub fn lower_ascii(text: &mut [u8]) {
    if text.len() < BLOCK {
        return text.make_ascii_lowercase();
    }
    let Range { start, end } = text.as_mut_ptr_range();
    // `A..=Z` plus this are the largest signed bytes, so one comparison finds them.
    let shift = 0x7F - b'Z';
    // SAFETY: a block starts not further than at `end - 32`.
    unsafe {
        asm!(
            // The last block is read before the loop changes a part of it: reading what has just
            // been written is slow.
            "vmovdqu {tail}, [{last}]",
            "2:",
            "vmovdqu {block}, [{at}]",
            "vpaddb {capital}, {block}, {shift}",
            "vpcmpgtb {capital}, {capital}, {below_a}",
            "vpand {capital}, {capital}, {bit}",
            "vpor {block}, {block}, {capital}",
            "vmovdqu [{at}], {block}",
            "add {at}, 32",
            "cmp {at}, {last}",
            "jb 2b",
            "vpaddb {capital}, {tail}, {shift}",
            "vpcmpgtb {capital}, {capital}, {below_a}",
            "vpand {capital}, {capital}, {bit}",
            "vpor {tail}, {tail}, {capital}",
            "vmovdqu [{last}], {tail}",
            at = inout(reg) start => _,
            last = in(reg) end.wrapping_sub(32),
            shift = in(ymm_reg) block_of(shift),
            below_a = in(ymm_reg) block_of(b'A' - 1 + shift),
            bit = in(ymm_reg) block_of(b'a' - b'A'),
            block = out(ymm_reg) _,
            capital = out(ymm_reg) _,
            tail = out(ymm_reg) _,
            options(nostack),
        );
    }
}

/// Numbers for `lower_cyrillic`, a block of each.
#[repr(C, align(32))]
struct Numbers([[u8; BLOCK]; 12]);

static NUMBERS: Numbers = Numbers([
    // 0, 32, 64: the first bytes of the letters.
    [0xD0; BLOCK],
    [0xD1; BLOCK],
    [0xD2; BLOCK],
    // 96: the low half of a byte.
    [0x0F; BLOCK],
    // 128: what to add to the second byte of a capital letter after 0xD0.
    by_high_half(0x10, 0x20, 0xE0),
    // 160: whether its first byte becomes 0xD1.
    by_high_half(0xFF, 0x00, 0xFF),
    // 192: the second byte of Ґ.
    [0x90; BLOCK],
    // 224, 256: the second byte of ё, what to add to get е.
    [0x91; BLOCK],
    [0xB5 - 0x91; BLOCK],
    // 288, 320, 352: capital Latin letters, as in `lower_ascii`.
    [0x7F - b'Z'; BLOCK],
    [b'A' - 1 + 0x7F - b'Z'; BLOCK],
    [b'a' - b'A'; BLOCK],
]);

/// A table for `vpshufb`: values for bytes 0x8_, 0x9_ and 0xA_, zero for the others.
const fn by_high_half(at_8: u8, at_9: u8, at_a: u8) -> [u8; BLOCK] {
    let mut table = [0; BLOCK];
    // The instruction looks up each half of a block on its own.
    (table[0x8], table[0x9], table[0xA]) = (at_8, at_9, at_a);
    (table[0x18], table[0x19], table[0x1A]) = (at_8, at_9, at_a);
    table
}

#[target_feature(enable = "avx2")]
pub fn lower_cyrillic(text: &mut [u8]) {
    let len = text.len();
    if len < BLOCK {
        let mut block = [0; BLOCK];
        block[..len].copy_from_slice(text);
        lower_cyrillic(&mut block);
        text.copy_from_slice(&block[..len]);
        return;
    }
    let Range { start, end } = text.as_mut_ptr_range();
    // SAFETY: a block starts not further than at `end - 32`.
    unsafe {
        asm!(
            "2:",
            // What is before every byte: the first byte of its letter, if this is the second one.
            "vperm2i128 {t}, {block}, {block}, 0x08",
            "vpalignr {t}, {block}, {t}, 15",
            "vpcmpeqb {after_d0}, {t}, [{numbers}]",
            "vpcmpeqb {after_d1}, {t}, [{numbers} + 32]",
            "vpcmpeqb {after_d2}, {t}, [{numbers} + 64]",
            // Second bytes of capital letters after 0xD0.
            "vpsrlw {t}, {block}, 4",
            "vpand {t}, {t}, [{numbers} + 96]",
            "vmovdqa {new}, [{numbers} + 128]",
            "vpshufb {new}, {new}, {t}",
            "vpand {new}, {new}, {after_d0}",
            "vpaddb {new}, {new}, {block}",
            "vmovdqa {to_d1}, [{numbers} + 160]",
            "vpshufb {to_d1}, {to_d1}, {t}",
            "vpand {to_d1}, {to_d1}, {after_d0}",
            // Ґ: the second byte plus one.
            "vpcmpeqb {t}, {block}, [{numbers} + 192]",
            "vpand {t}, {t}, {after_d2}",
            "vpsubb {new}, {new}, {t}",
            // ё, even if it was Ё a moment ago, becomes е and its first byte 0xD0.
            "vpor {after_d1}, {after_d1}, {to_d1}",
            "vpcmpeqb {to_d0}, {new}, [{numbers} + 224]",
            "vpand {to_d0}, {to_d0}, {after_d1}",
            "vpand {t}, {to_d0}, [{numbers} + 256]",
            "vpaddb {new}, {new}, {t}",
            // First bytes: plus one, minus one or nothing. The marks are still at the second bytes.
            "vpsubb {to_d0}, {to_d0}, {to_d1}",
            "vperm2i128 {t}, {to_d0}, {to_d0}, 0x81",
            "vpalignr {t}, {t}, {to_d0}, 1",
            "vpaddb {new}, {new}, {t}",
            // Latin letters.
            "vpaddb {t}, {block}, [{numbers} + 288]",
            "vpcmpgtb {t}, {t}, [{numbers} + 320]",
            "vpand {t}, {t}, [{numbers} + 352]",
            "vpaddb {new}, {new}, {t}",
            // If the last byte is the first one of a letter, the next block starts with it.
            "lea {next}, [{at} + 31]",
            "cmp byte ptr [{next}], 0xC0",
            "adc {next}, 0",
            "cmp {next}, {last}",
            "ja 3f",
            // Reading what has just been written is slow, so the next block is read first.
            "vmovdqu {block}, [{next}]",
            "vmovdqu [{at}], {new}",
            "mov {at}, {next}",
            "jmp 2b",
            // The last block. Letters that are already small stay the same.
            "3:",
            "vmovdqu [{at}], {new}",
            "cmp {at}, {last}",
            "je 4f",
            "mov {at}, {last}",
            "vmovdqu {block}, [{at}]",
            "jmp 2b",
            "4:",
            at = inout(reg) start => _,
            last = in(reg) end.wrapping_sub(32),
            next = out(reg) _,
            numbers = in(reg) &NUMBERS,
            block = inout(ymm_reg) _mm256_loadu_si256(start.cast()) => _,
            new = out(ymm_reg) _,
            t = out(ymm_reg) _,
            after_d0 = out(ymm_reg) _,
            after_d1 = out(ymm_reg) _,
            after_d2 = out(ymm_reg) _,
            to_d0 = out(ymm_reg) _,
            to_d1 = out(ymm_reg) _,
            options(nostack),
        );
    }
}
