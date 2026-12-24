//! Token estimates. They use OpenAI's public `o200k_base` vocabulary; no other vendor's exact
//! count is available offline, so treat the numbers as estimates.

use std::sync::LazyLock;

use tiktoken_rs::CoreBPE;

/// Takes about 0.1 s to load, so nothing touches it until a result is large enough to matter.
static BPE: LazyLock<CoreBPE> =
    LazyLock::new(|| tiktoken_rs::o200k_base().expect("the vocabulary is embedded"));

/// Encoding cost can grow faster than linearly on repetitive text, so encode in pieces.
const PIECE: usize = 8192;

pub fn count(text: &str) -> usize {
    let mut rest = text;
    let mut n = 0;
    while !rest.is_empty() {
        let (head, tail) = rest.split_at(floor_boundary(rest, PIECE));
        n += BPE.encode_ordinary(head).len();
        rest = tail;
    }
    n
}

/// Whether `text` has more than `limit` tokens. Cheap for short text.
pub fn exceeds(text: &str, limit: usize) -> bool {
    // A token is at least one byte.
    text.len() > limit && count(text) > limit
}

pub fn human(n: usize) -> String {
    if n < 1000 { n.to_string() } else { format!("{:.1}k", n as f64 / 1000.0) }
}

/// Largest char boundary at or below `max`.
pub fn floor_boundary(s: &str, max: usize) -> usize {
    if s.len() <= max {
        return s.len();
    }
    (0..=max).rev().find(|&i| s.is_char_boundary(i)).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_across_pieces() {
        assert_eq!(count(""), 0);
        let s = "日本語 text ".repeat(5000);
        let n = count(&s);
        assert!(n > 10_000 && n < s.len());
        assert!(exceeds(&s, 10_000));
        assert!(!exceeds("short", 100));
        assert_eq!(floor_boundary("日本", 4), 3);
    }
}
