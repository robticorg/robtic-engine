//! Text normalization for word lists: the same message written many ways matches the same word.
//!
//! - Unicode NFKC (full-width and styled letters → plain), lower case
//! - Arabic folding: أ إ آ ٱ → ا, ة → ه, ى → ي, diacritics and tatweel removed
//! - Leetspeak: @ → a, 0 → o, 1 → i, 3 → e, 4 → a, 5 → s, $ → s, 7 → t
//! - Letters split up to dodge filters are joined: "f u c k", "f.u.c.k", "f-u-c-k" → "fuck"
//! - Repeated letters collapse: "fuuuuck" → "fuck" (applied to list words too, so both sides agree)

use regex::Regex;
use std::sync::LazyLock;
use unicode_normalization::UnicodeNormalization;

fn is_tashkeel(c: char) -> bool {
    matches!(c as u32, 0x0610..=0x061A | 0x064B..=0x065F | 0x0670 | 0x06D6..=0x06ED)
}

pub fn fold_arabic(text: &str) -> String {
    text.chars()
        .filter(|&c| !is_tashkeel(c) && c != '\u{0640}')
        .map(|c| match c {
            'أ' | 'إ' | 'آ' | 'ٱ' => 'ا',
            'ة' => 'ه',
            'ى' => 'ي',
            other => other,
        })
        .collect()
}

fn leet(c: char) -> char {
    match c {
        '@' | '4' => 'a',
        '0' => 'o',
        '1' | '!' => 'i',
        '3' => 'e',
        '5' | '$' => 's',
        '7' => 't',
        other => other,
    }
}

/// Single letters separated by a space or one punctuation mark, at least three in a row: "f u c k", "f.u.c.k".
static SPLIT_LETTERS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?:^|\s)((?:\w[\s.\-_*,|]){2,}\w)(?:\s|$)").unwrap());
static SEPARATORS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\s.\-_*,|]").unwrap());

fn collapse_repeats(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last = None;
    for c in text.chars() {
        if Some(c) == last && c.is_alphabetic() {
            continue;
        }
        out.push(c);
        last = Some(c);
    }
    out
}

/// The normalised form of a message or of a list word. Both sides go through this, so they compare equal.
pub fn normalize(text: &str) -> String {
    let t: String = text.nfkc().collect::<String>().to_lowercase();
    let t = fold_arabic(&t);
    let t: String = t.chars().map(leet).collect();
    // Join split-up letters (run twice: one pass can leave a neighbour's separator behind).
    let mut t = t;
    for _ in 0..2 {
        t = SPLIT_LETTERS.replace_all(&t, |c: &regex::Captures| format!(" {} ", SEPARATORS.replace_all(&c[1], ""))).into_owned();
    }
    let t = collapse_repeats(&t);
    t.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folds_disguises() {
        assert_eq!(normalize("F U C K you"), "fuck you");
        assert_eq!(normalize("f.u.c.k"), "fuck");
        assert_eq!(normalize("fuuuuck"), "fuck");
        assert_eq!(normalize("$h1t"), "shit");
        assert_eq!(normalize("مَرحباً"), "مرحبا");
        assert_eq!(normalize("Ｈｅｌｌｏ"), "helo");
    }

    #[test]
    fn keeps_normal_sentences() {
        assert_eq!(normalize("I am a cat"), "i am a cat");
    }
}
