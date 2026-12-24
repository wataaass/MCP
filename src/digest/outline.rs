//! Digest of irregular JSON: one line per container, nearest to the root first.

use std::collections::VecDeque;

use crate::json::Json;
use crate::path::join;
use crate::table::{Cell, Rows, cut};
use crate::tokens;

pub fn outline(root: &Json, base: &str, budget: usize) -> String {
    let mut out = String::new();
    let mut used = 0;
    let mut queue = VecDeque::from([(base.to_owned(), root)]);
    while let Some((path, v)) = queue.pop_front() {
        let line = describe(&path, v, &mut queue);
        used += tokens::count(&line) + 1;
        if used > budget && !out.is_empty() {
            out += &format!("(outline cut here; {} more values, starting at {path})\n", queue.len() + 1);
            break;
        }
        out += &line;
        out.push('\n');
    }
    out.pop();
    out
}

fn describe<'a>(path: &str, v: &'a Json, queue: &mut VecDeque<(String, &'a Json)>) -> String {
    let weight = || format!("~{} tokens", tokens::human(tokens::count(&v.to_text())));
    if let Some(rows) = Rows::of(v) {
        let n = rows.items.len();
        let what = if rows.keyed { "keyed objects" } else { "items" };
        let mut s = format!("{path}: {n} {what}, {}", weight());
        if let Some((label, first)) = rows.items.first() {
            if rows.keyed {
                s += &format!(", keys {} … {}", label, rows.items[n - 1].0);
            }
            match first {
                Json::Obj(m) => {
                    let names: Vec<&str> = m.iter().map(|(k, _)| k.as_str()).collect();
                    s += &format!("; first has fields {}", cut(&names.join(", "), 300));
                }
                v => s += &format!("; first is {}", cut(&v.to_text(), 80)),
            }
        }
        return s;
    }
    match v {
        Json::Obj(m) => {
            let mut parts = Vec::new();
            for (k, v) in m {
                parts.push(match v {
                    Json::Obj(m) if !m.is_empty() => format!("{k}: {{{} keys}}", m.len()),
                    Json::Arr(a) if !a.is_empty() => format!("{k}: [{} items]", a.len()),
                    Json::Str(s) if s.len() > 200 => format!("{k}: long text"),
                    v => {
                        parts.push(format!("{k}={}", cut(&v.to_text(), 80)));
                        continue;
                    }
                });
                queue.push_back((join(path, k), v));
            }
            format!("{path}: {}", cut(&parts.join("; "), 1500))
        }
        Json::Str(s) => {
            let start = Cell::One(v).render(100);
            format!("{path}: text, {} lines, {}: {start}", s.lines().count(), weight())
        }
        v => format!("{path}: {}", v.to_text()),
    }
}
