//! Digest of plain text: size, beginning, end, and lines that look like errors.

use super::Hint;
use crate::table::cut;
use crate::tokens;

const LINE_MAX: usize = 300;
const NOTABLE_MAX: usize = 10;

pub fn digest(s: &str, path: &str, hint: &Hint, budget: usize) -> String {
    let lines = lines(s);
    let n = lines.len();
    let show = |i: usize| format!("{i}: {}\n", cut(lines[i], LINE_MAX));

    let mut head = String::new();
    let mut used = 0;
    let mut first = 0;
    while first < n {
        let line = show(first);
        used += tokens::count(&line);
        if used > budget / 2 && first > 0 {
            break;
        }
        head += &line;
        first += 1;
    }

    let mut tail = Vec::new();
    let mut last = n;
    used = 0;
    while last > first {
        let line = show(last - 1);
        used += tokens::count(&line);
        if used > budget / 4 {
            break;
        }
        tail.push(line);
        last -= 1;
    }
    tail.reverse();

    let hits: Vec<usize> = (first..last).filter(|&i| notable(lines[i])).collect();
    let mut notes = String::new();
    if !hits.is_empty() {
        notes = format!("-- {} lines in between look like errors", hits.len());
        notes += if hits.len() > NOTABLE_MAX { ", first ones:\n" } else { ":\n" };
        for &i in hits.iter().take(NOTABLE_MAX) {
            notes += &format!("{i}: {}\n", cut(lines[i], LINE_MAX / 2));
        }
    }
    let mut out = format!("{path}: text, {n} lines, ~{} tokens\n{head}", tokens::human(tokens::count(s)));
    if last > first {
        out += &format!("-- lines {first}-{} omitted\n{notes}{}", last - 1, tail.concat());
        out += &format!("next: {}", hint.from(path, first));
    }
    out
}

/// Lines, with very long ones split so that every part can be paged.
pub fn lines(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    for mut line in s.lines() {
        loop {
            let (a, b) = line.split_at(tokens::floor_boundary(line, 1000));
            out.push(a);
            if b.is_empty() {
                break;
            }
            line = b;
        }
    }
    out
}

fn notable(line: &str) -> bool {
    let l = line.to_ascii_lowercase();
    ["error", "panic", "exception", "fatal", "failed", "traceback"].iter().any(|w| l.contains(w))
}
