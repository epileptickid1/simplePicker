//! How texts are compared: letter case, apostrophes and a forgotten keyboard layout.

use std::iter;

use crate::kernels;

const APOSTROPHES: [char; 6] = ['’', '‘', 'ʼ', '`', '´', '′'];

// The same keys in three layouts.
const LATIN: &str = r"`qwertyuiop[]\asdfghjkl;'zxcvbnm,.";
const RUSSIAN: &str = r"ёйцукенгшщзхъ\фывапролджэячсмитьбю";
const UKRAINIAN: &str = r"'йцукенгшщзхїґфівапролджєячсмитьбю";

/// Text as the search sees it: lower case, `ё` as `е`, one kind of apostrophe.
/// Every character stays one character.
pub fn fold(text: &str) -> Vec<u8> {
    let mut bytes = text.replace(APOSTROPHES, "'").into_bytes();
    if kernels::is_ascii(&bytes) {
        kernels::lower_ascii(&mut bytes);
    } else {
        kernels::lower_cyrillic(&mut bytes);
    }
    bytes
}

pub fn words(query: &str) -> Vec<Vec<u8>> {
    query.split_whitespace().map(fold).collect()
}

pub fn has(folded: &[u8], word: &[u8]) -> bool {
    kernels::find_substr(folded, word).is_some()
}

/// The query as it would look if it was typed in another layout.
pub fn other_layouts(query: &str) -> Vec<String> {
    let query = query.to_lowercase();
    let mut others = Vec::new();
    for (from, to) in [
        (RUSSIAN, LATIN),
        (UKRAINIAN, LATIN),
        (LATIN, RUSSIAN),
        (LATIN, UKRAINIAN),
    ] {
        let other: String = query.chars().map(|c| same_key(c, from, to)).collect();
        if other != query && !others.contains(&other) {
            others.push(other);
        }
    }
    others
}

/// The Latin letter on the key that typed `c`: shortcuts work in any layout.
pub fn latin_key(c: char) -> char {
    let c = c.to_lowercase().next().unwrap_or(c);
    if c.is_ascii() {
        return c;
    }
    same_key(same_key(c, RUSSIAN, LATIN), UKRAINIAN, LATIN)
}

fn same_key(c: char, from: &str, to: &str) -> char {
    let key = from.chars().position(|k| k == c);
    key.and_then(|key| to.chars().nth(key)).unwrap_or(c)
}

/// Tells for every byte of a text whether it belongs to a match.
pub fn matches(text: &str, words: &[Vec<u8>]) -> Vec<bool> {
    if words.is_empty() {
        return vec![false; text.len()];
    }
    let folded = fold(text);
    let mut found = vec![false; folded.len()];
    for word in words {
        let mut from = 0;
        while let Some(i) = kernels::find_substr(&folded[from..], word) {
            found[from + i..from + i + word.len()].fill(true);
            from += i + 1;
        }
    }
    // Folding keeps the number of characters, but not their length in bytes.
    let is_start = |(byte, _): &(&u8, bool)| **byte & 0xC0 != 0x80;
    let characters = folded.iter().zip(found).filter(is_start);
    text.chars()
        .zip(characters)
        .flat_map(|(c, (_, found))| iter::repeat_n(found, c.len_utf8()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn finds(text: &str, query: &str) -> bool {
        let text = fold(text);
        words(query).iter().all(|word| has(&text, word))
    }

    #[test]
    fn ignores_case_yo_and_apostrophe_kind() {
        assert!(finds("Fix AUTH middleware", "auth fix"));
        assert!(finds("Ещё раз ПРО Ёлку", "еще елку про"));
        assert!(finds("еще раз", "ЕЩЁ"));
        assert!(finds("Лабораторна: комп’ютерні мережі", "КОМП'ЮТЕР"));
        assert!(finds("комп'ютерні", "компʼютерні"));
        assert!(finds("ЇЖАК ЄДНІСТЬ ҐАНОК ІДЕЯ", "їжак єдність ґанок ідея"));
        assert!(!finds("Fix auth middleware", "auth orders"));
    }

    #[test]
    fn tries_other_layouts() {
        assert_eq!(other_layouts("фгер")[0], "auth");
        assert_eq!(other_layouts("еуыеы")[0], "tests");
        assert!(other_layouts("еуіеі").contains(&"tests".to_owned()));
        assert!(other_layouts("ghbdtn").contains(&"привет".to_owned()));
        assert!(other_layouts("vtht;s").contains(&"мережі".to_owned()));
        assert!(other_layouts("Еудупкфь").contains(&"telegram".to_owned()));
        assert!(other_layouts("123").is_empty());
    }

    #[test]
    fn shortcuts_ignore_the_layout() {
        for (typed, key) in [('з', 'p'), ('т', 'n'), ('п', 'g'), ('с', 'c'), ('С', 'c')] {
            assert_eq!(latin_key(typed), key);
        }
        assert_eq!(latin_key('P'), 'p');
        assert_eq!(latin_key('і'), 's');
    }

    #[test]
    fn finds_matches_in_the_original_text() {
        // The found characters, all others as dots.
        let marked = |text: &str, query| -> String {
            let found = matches(text, &words(query));
            assert_eq!(found.len(), text.len());
            text.char_indices()
                .map(|(i, c)| if found[i] { c } else { '.' })
                .collect()
        };
        assert_eq!(
            marked("Мой комп’ютер и Ёлка", "комп'ю елк"),
            "....комп’ю......Ёлк."
        );
        assert_eq!(marked("aaaba", "aa"), "aaa..");
        assert_eq!(marked("nothing", ""), ".......");
        assert_eq!(marked("", "x"), "");
        // All bytes of a character have the same answer.
        assert_eq!(matches("’", &words("'")), [true; 3]);
    }
}
