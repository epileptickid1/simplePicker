use std::ffi::c_void;
use std::ptr;

use super::*;

/// The largest text here: two steps of four blocks and some more.
const LONGEST: usize = 300;

fn page_size() -> usize {
    #[cfg(unix)]
    {
        // Apple Silicon uses 16 KiB pages rather than 4 KiB.
        // SAFETY: sysconf only reads a system constant.
        let size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        usize::try_from(size).expect("positive page size")
    }
    #[cfg(not(unix))]
    {
        4096
    }
}

/// A page between two protected ones: a step outside of it crashes the tests.
struct Page {
    ptr: *mut u8,
    size: usize,
}

impl Page {
    fn new() -> Self {
        let size = page_size();
        // SAFETY: only the new memory is changed. It is left to the end of the tests.
        unsafe {
            let start = memory(3 * size).cast::<u8>();
            for page in [0, 2] {
                protect(start.add(page * size).cast(), size);
            }
            Self {
                ptr: start.add(size),
                size,
            }
        }
    }

    /// The text at the very start of the page and at its very end, so also at any address.
    fn each_side(&mut self, text: &[u8], mut check: impl FnMut(&mut [u8])) {
        // Capital letters around the text would show that something else was changed too.
        // SAFETY: the page is ours and may be written.
        let page = unsafe { std::slice::from_raw_parts_mut(self.ptr, self.size) };
        for from in [0, self.size - text.len()] {
            let place = from..from + text.len();
            page.fill(b'Q');
            page[place.clone()].copy_from_slice(text);
            check(&mut page[place.clone()]);
            page[place].fill(b'Q');
            assert!(page.iter().all(|&b| b == b'Q'));
        }
    }
}

#[cfg(windows)]
unsafe fn memory(len: usize) -> *mut c_void {
    const RESERVE_AND_COMMIT: u32 = 0x3000;
    const READ_WRITE: u32 = 0x04;
    // SAFETY: the system chooses a free place.
    let start = unsafe { VirtualAlloc(ptr::null_mut(), len, RESERVE_AND_COMMIT, READ_WRITE) };
    assert!(!start.is_null());
    start
}

#[cfg(windows)]
unsafe fn protect(page: *mut c_void, len: usize) {
    const NO_ACCESS: u32 = 0x01;
    // SAFETY: the caller owns the page.
    assert_ne!(unsafe { VirtualProtect(page, len, NO_ACCESS, &mut 0) }, 0);
}

#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn VirtualAlloc(at: *mut c_void, len: usize, kind: u32, access: u32) -> *mut c_void;
    fn VirtualProtect(at: *mut c_void, len: usize, access: u32, old: *mut u32) -> i32;
}

#[cfg(unix)]
unsafe fn memory(len: usize) -> *mut c_void {
    let access = libc::PROT_READ | libc::PROT_WRITE;
    let kind = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS;
    // SAFETY: the system chooses a free place.
    let start = unsafe { libc::mmap(ptr::null_mut(), len, access, kind, -1, 0) };
    assert_ne!(start, libc::MAP_FAILED);
    start
}

#[cfg(unix)]
unsafe fn protect(page: *mut c_void, len: usize) {
    // SAFETY: the caller owns the page.
    assert_eq!(unsafe { libc::mprotect(page, len, libc::PROT_NONE) }, 0);
}

/// The same numbers every time.
struct Random(u32);

impl Random {
    fn below(&mut self, limit: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0 as usize % limit
    }

    fn text(&mut self, len: usize, bytes: &[u8]) -> Vec<u8> {
        (0..len).map(|_| bytes[self.below(bytes.len())]).collect()
    }
}

#[test]
fn find_byte_sees_every_position() {
    let mut page = Page::new();
    for len in 0..=LONGEST {
        page.each_side(&vec![b'x'; len], |hay| {
            assert_eq!(find_byte(hay, b'\n'), None);
            #[cfg(target_arch = "x86_64")]
            assert_eq!(sse2::find_byte(hay, b'\n'), None);
            for at in 0..len {
                hay[at] = b'\n';
                assert_eq!(find_byte(hay, b'\n'), Some(at), "{len}");
                #[cfg(target_arch = "x86_64")]
                assert_eq!(sse2::find_byte(hay, b'\n'), Some(at), "sse2 {len}");
                hay[at] = b'x';
            }
        });
    }
}

#[test]
fn is_ascii_sees_every_position() {
    let mut page = Page::new();
    for len in 0..=LONGEST {
        page.each_side(&vec![0x7F; len], |text| {
            assert!(is_ascii(text), "{len}");
            for at in 0..len {
                text[at] = 0x80;
                assert!(!is_ascii(text), "{at} of {len}");
                text[at] = 0;
            }
        });
    }
}

#[test]
fn find_substr_sees_every_position() {
    let mut page = Page::new();
    let long: Vec<u8> = (b'a'..=b'z').chain(b'0'..=b'9').collect();
    let needles = [
        &b"a"[..],
        b"ab",
        b"abc",
        br#""type":"user""#,
        "п".as_bytes(),
        "ещё".as_bytes(),
        &long[..32],
        &long,
    ];
    for needle in needles {
        for len in 0..=120 {
            page.each_side(&vec![b'-'; len], |hay| {
                assert_eq!(find_substr(hay, needle), None);
                #[cfg(target_arch = "x86_64")]
                assert_eq!(sse2::find_substr(hay, needle), None);
                for at in 0..(len + 1).saturating_sub(needle.len()) {
                    hay[at..at + needle.len()].copy_from_slice(needle);
                    assert_eq!(find_substr(hay, needle), Some(at), "{len}");
                    #[cfg(target_arch = "x86_64")]
                    assert_eq!(sse2::find_substr(hay, needle), Some(at), "sse2 {len}");
                    hay[at..at + needle.len()].fill(b'-');
                }
            });
        }
    }
}

#[test]
fn searches_give_the_same_as_plain_rust() {
    let mut page = Page::new();
    let mut random = Random(1);
    // Few different bytes, so there are many places where a needle almost fits.
    for bytes in [
        &b"ab"[..],
        b"\"ab\\",
        "аб".as_bytes(),
        b"ab\n\"\xD0\x90\xFF\0",
    ] {
        for _ in 0..3000 {
            let len = random.below(LONGEST);
            let hay = random.text(len, bytes);
            let len = 1 + random.below(8);
            let needle = random.text(len, bytes);
            page.each_side(&hay, |hay| {
                let expected = plain::find_substr(hay, &needle);
                assert_eq!(find_substr(hay, &needle), expected, "{needle:?} in {hay:?}");
                #[cfg(target_arch = "x86_64")]
                assert_eq!(
                    sse2::find_substr(hay, &needle),
                    expected,
                    "sse2 {needle:?} in {hay:?}"
                );
                let byte = needle[0];
                let expected_byte = plain::find_byte(hay, byte);
                assert_eq!(find_byte(hay, byte), expected_byte);
                #[cfg(target_arch = "x86_64")]
                assert_eq!(sse2::find_byte(hay, byte), expected_byte);
                assert_eq!(is_ascii(hay), plain::is_ascii(hay));
            });
        }
    }
}

#[test]
fn letters_change_as_in_plain_rust() {
    let mut page = Page::new();
    let mut random = Random(2);
    let letters: Vec<char> = ('\u{400}'..='\u{4FF}')
        .chain("AZaz09 @[`{’€🦀".chars())
        .collect();
    // Bytes in any order: also halves of letters and what no text can have.
    let halves = b"\xD0\xD0\xD0\xD1\xD2\x80\x81\x8F\x90\x91\x9F\xA0\xAF\xB0Z";
    let any: Vec<u8> = (0..=255).collect();
    for n in 0..12_000 {
        let len = random.below(LONGEST);
        let text = match n % 3 {
            0 => (0..len / 2)
                .map(|_| letters[random.below(letters.len())])
                .collect::<String>()
                .into_bytes(),
            1 => random.text(len, halves),
            _ => random.text(len, &any),
        };
        let mut latin = text.clone();
        plain::lower_ascii(&mut latin);
        page.each_side(&text, |text| {
            lower_ascii(text);
            assert_eq!(text, latin);
        });
        #[cfg(target_arch = "x86_64")]
        page.each_side(&text, |text| {
            sse2::lower_ascii(text);
            assert_eq!(text, latin);
        });
        let mut all = text.clone();
        plain::lower_cyrillic(&mut all);
        page.each_side(&text, |text| {
            lower_cyrillic(text);
            assert_eq!(text, all);
        });
    }
}

#[test]
fn lowers_cyrillic_like_the_standard_library() {
    // Every character of the Cyrillic block, with Latin around it, at every place of a block.
    for c in ('\u{400}'..='\u{4FF}').chain("AZaz09 й’€🦀".chars()) {
        let lower = match c {
            'Ё' | 'ё' => 'е',
            'Ѐ'..='Я' | 'Ґ' | 'A' | 'Z' => c.to_lowercase().next().unwrap(),
            _ => c,
        };
        for before in 0..70 {
            let text = |x: &str, c| format!("{}{c}{x}{c}", x.repeat(before)).into_bytes();
            for lower_cyrillic in [lower_cyrillic, plain::lower_cyrillic] {
                let mut changed = text("X", c);
                lower_cyrillic(&mut changed);
                assert_eq!(changed, text("x", lower), "{c}");
            }
        }
    }
}
