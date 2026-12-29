//! Speed of the kernels next to plain Rust and the `memchr` crate: `cargo bench --bench kernels`.

use std::hint::black_box;
use std::time::Instant;

use memchr::{memchr, memmem};

#[allow(dead_code, unused_imports)]
#[path = "../src/kernels/mod.rs"]
mod kernels;
use kernels::plain;

/// As much as is read from a log at once.
const SIZE: usize = 64 * 1024;

const LOG: &str = r#"{"type":"event_msg", "payload":{"type":"function_call_output", "output":"let x = f(y); // \"done\"\n", "role":"assistant", "content":[{"type":"output_text", "text":"The file is ready, "timestamp":"2026-12-25T00:00:00.000Z", 12345 }]}}"#;
const ENGLISH: &str = "the a to of and in is that for it on with as be this are file function line test Error run list check program terminal search fast works button project window add fix show Result after each stage";
const RUSSIAN: &str = "и в не на что с как это но по мы из для они так когда уже нет если нужно файл функция строка тест Ошибка запуск список проверить программа терминал поиск быстро кнопка проект ещё показать После каждого этапа";

type FindByte = fn(&[u8], u8) -> Option<usize>;
type FindSubstr = fn(&[u8], &[u8]) -> Option<usize>;

fn main() {
    let (log, mut english, mut russian) = (log(), text(ENGLISH), text(RUSSIAN));
    #[cfg(target_arch = "x86_64")]
    {
        println!(
            "{:<36}{:>9}{:>9}{:>9}{:>9}",
            "GB/s", "plain", "sse2", "avx2", "memchr"
        );

        let find: [FindByte; 4] = [
            plain::find_byte,
            kernels::sse2::find_byte,
            kernels::find_byte,
            |hay, needle| memchr(needle, hay),
        ];
        row("find_byte: lines of a log", find, |find| lines(&log, find));

        let find: [FindSubstr; 4] = [
            plain::find_substr,
            kernels::sse2::find_substr,
            kernels::find_substr,
            memmem::find,
        ];
        let mark = br#""UserMessage""#;
        row("find_substr: a mark in a log", find, |find| {
            find(&log, mark)
        });
        let word = "сообщение".as_bytes();
        row("find_substr: a word in Russian", find, |find| {
            find(&russian, word)
        });

        let is_ascii: [fn(&[u8]) -> bool; 2] = [plain::is_ascii, kernels::is_ascii];
        row("is_ascii", is_ascii, |is_ascii| is_ascii(&english));
        let lower: [fn(&mut [u8]); 3] = [
            plain::lower_ascii,
            kernels::sse2::lower_ascii,
            kernels::lower_ascii,
        ];
        row("lower_ascii", lower, |lower| lower(&mut english));
        let lower: [fn(&mut [u8]); 2] = [plain::lower_cyrillic, kernels::lower_cyrillic];
        row("lower_cyrillic", lower, |lower| lower(&mut russian));
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        println!("{:<36}{:>9}{:>9}{:>9}", "GB/s", "plain", "kernel", "memchr");

        let find: [FindByte; 3] = [plain::find_byte, kernels::find_byte, |hay, needle| {
            memchr(needle, hay)
        }];
        row("find_byte: lines of a log", find, |find| lines(&log, find));

        let find: [FindSubstr; 3] = [plain::find_substr, kernels::find_substr, memmem::find];
        let mark = br#""UserMessage""#;
        row("find_substr: a mark in a log", find, |find| {
            find(&log, mark)
        });
        let word = "сообщение".as_bytes();
        row("find_substr: a word in Russian", find, |find| {
            find(&russian, word)
        });

        let is_ascii: [fn(&[u8]) -> bool; 2] = [plain::is_ascii, kernels::is_ascii];
        row("is_ascii", is_ascii, |is_ascii| is_ascii(&english));
        let lower: [fn(&mut [u8]); 2] = [plain::lower_ascii, kernels::lower_ascii];
        row("lower_ascii", lower, |lower| lower(&mut english));
        let lower: [fn(&mut [u8]); 2] = [plain::lower_cyrillic, kernels::lower_cyrillic];
        row("lower_cyrillic", lower, |lower| lower(&mut russian));
    }
}

/// The best speeds of the same work done by different functions.
fn row<F: Copy, T, const N: usize>(what: &str, functions: [F; N], mut work: impl FnMut(F) -> T) {
    const RUNS: usize = 40;
    print!("{what:<36}");
    for function in functions {
        let times = (0..300).map(|_| {
            let start = Instant::now();
            for _ in 0..RUNS {
                // The compiler must not know which function it is and what it is called with.
                black_box(work(black_box(function)));
            }
            start.elapsed()
        });
        let best = times.min().unwrap();
        print!("{:>9.1}", (SIZE * RUNS) as f64 / best.as_nanos() as f64);
    }
    println!();
}

fn lines(mut text: &[u8], find: FindByte) -> usize {
    let mut count = 0;
    while let Some(end) = find(text, b'\n') {
        text = &text[end + 1..];
        count += 1;
    }
    count
}

/// Made-up text: the words in any order, but the same every time.
fn text(words: &str) -> Vec<u8> {
    let words: Vec<_> = words.split(' ').collect();
    let mut text = String::new();
    let mut random = 1_u32;
    while text.len() < SIZE {
        random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        text += words[random as usize / 65_536 % words.len()];
        text.push(' ');
    }
    let mut text = text.into_bytes();
    text.truncate(SIZE);
    text
}

/// Lines as long as in the logs of the agents: half of them are shorter than a kilobyte, but
/// most of the text is in the long ones.
fn log() -> Vec<u8> {
    let mut text = text(LOG);
    let mut end = 0;
    for len in [431, 917, 640, 11_414, 520, 2_500].into_iter().cycle() {
        end += len;
        match text.get_mut(end) {
            Some(byte) => *byte = b'\n',
            None => return text,
        }
    }
    text
}
