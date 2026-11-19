//! Word lists with Discord's wildcard rules, matched in one pass (Aho-Corasick) over the normalised message.
//!
//! `cat*` the word starts with · `*cat` ends with · `*cat*` anywhere · `cat` the whole word (or phrase).

use crate::normalize::normalize;
use aho_corasick::{AhoCorasick, MatchKind};

#[derive(Debug, Clone, Copy)]
struct Entry {
    start: bool,
    end: bool,
}

pub struct WordMatcher {
    ac: Option<AhoCorasick>,
    entries: Vec<Entry>,
    words: Vec<String>,
    allow: Option<AhoCorasick>,
}

fn is_word_char(c: Option<char>) -> bool {
    c.is_some_and(|c| c.is_alphanumeric() || c == '_')
}

impl WordMatcher {
    /// `allow`: words that never trigger (a match fully inside an allowed word is ignored).
    pub fn new(words: &[String], allow: &[String]) -> Self {
        let mut cores = Vec::new();
        let mut entries = Vec::new();
        let mut originals = Vec::new();
        for w in words {
            let w = w.trim();
            if w.is_empty() {
                continue;
            }
            let start = !w.starts_with('*');
            let end = !w.ends_with('*');
            let core = normalize(w.trim_matches('*'));
            if core.is_empty() {
                continue;
            }
            cores.push(core);
            entries.push(Entry { start, end });
            originals.push(w.to_string());
        }
        let ac = (!cores.is_empty()).then(|| AhoCorasick::builder().match_kind(MatchKind::Standard).build(&cores).expect("word list"));
        let allow_words: Vec<String> = allow.iter().map(|a| normalize(a)).filter(|a| !a.is_empty()).collect();
        let allow = (!allow_words.is_empty()).then(|| AhoCorasick::new(&allow_words).expect("allow list"));
        Self { ac, entries, words: originals, allow }
    }

    pub fn is_empty(&self) -> bool {
        self.ac.is_none()
    }

    /// The first list word the message contains (in its original spelling), if any.
    pub fn find(&self, message: &str) -> Option<&str> {
        let ac = self.ac.as_ref()?;
        let text = normalize(message);
        let allowed: Vec<(usize, usize)> = self.allow.as_ref().map(|a| a.find_overlapping_iter(&text).map(|m| (m.start(), m.end())).collect()).unwrap_or_default();
        for m in ac.find_overlapping_iter(&text) {
            let e = self.entries[m.pattern().as_usize()];
            let before = text[..m.start()].chars().next_back();
            let after = text[m.end()..].chars().next();
            if e.start && is_word_char(before) {
                continue;
            }
            if e.end && is_word_char(after) {
                continue;
            }
            if allowed.iter().any(|&(s, end)| s <= m.start() && m.end() <= end) {
                continue;
            }
            return Some(&self.words[m.pattern().as_usize()]);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wm(words: &[&str], allow: &[&str]) -> WordMatcher {
        WordMatcher::new(&words.iter().map(|s| s.to_string()).collect::<Vec<_>>(), &allow.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn wildcards_follow_discord() {
        let m = wm(&["cat", "dog*", "*fish", "*bird*"], &[]);
        assert!(m.find("my cat").is_some());
        assert!(m.find("concatenate").is_none());
        assert!(m.find("doggo").is_some());
        assert!(m.find("hotdog").is_none());
        assert!(m.find("catfish").is_some());
        assert!(m.find("bluebirds").is_some());
    }

    #[test]
    fn disguises_and_allow_list() {
        let m = wm(&["scam"], &[]);
        assert!(m.find("total S.C.A.M here").is_some());
        let m = wm(&["*ass*"], &["class", "pass"]);
        assert!(m.find("first class").is_none());
        assert!(m.find("you ass").is_some());
    }

    #[test]
    fn arabic_words() {
        let m = wm(&["كلب"], &[]);
        assert!(m.find("يا كلب").is_some());
        assert!(m.find("الكلبة").is_none());
    }
}
