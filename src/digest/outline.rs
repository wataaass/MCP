//! Digest of irregular JSON: one line per container, nearest to the root first.

use std::collections::VecDeque;

use crate::json::Json;
use crate::path::join;
use crate::table::{Cell, Columns, Rows, cut};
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
            let kinds = kinds(m);
            let mut parts = Vec::new();
            for (k, v) in m {
                if kinds.iter().any(|kind| kind.iter().any(|(name, _)| name == k)) {
                    continue;
                }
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
            let mut s = format!("{path}: {}", cut(&parts.join("; "), 1500));
            if !kinds.is_empty() {
                let total: usize = kinds.iter().map(Vec::len).sum();
                let gap = if parts.is_empty() { "" } else { "; " };
                let plural = if kinds.len() == 1 { "" } else { "s" };
                s += &format!("{gap}{total} objects of {} kind{plural}", kinds.len());
            }
            for kind in kinds {
                queue.push_back((join(path, &kind[0].0), kind[0].1));
                s += &describe_kind(kind);
            }
            s
        }
        Json::Str(s) => {
            let start = Cell::One(v).render(100);
            format!("{path}: text, {} lines, {}: {start}", s.lines().count(), weight())
        }
        v => format!("{path}: {}", v.to_text()),
    }
}

/// Sorts the objects in a large object by which fields they have. Empty if that says little.
fn kinds(m: &[(String, Json)]) -> Vec<Vec<(String, &Json)>> {
    let mut kinds: Vec<Vec<(String, &Json)>> = Vec::new();
    let mut total = 0;
    for (name, v) in m {
        let Json::Obj(fields) = v else { continue };
        if fields.is_empty() {
            continue;
        }
        total += 1;
        let alike = |kind: &[(String, &Json)]| {
            let Json::Obj(first) = kind[0].1 else { return false };
            let shared = fields.iter().filter(|(k, _)| kind[0].1.get(k).is_some()).count();
            shared * 2 >= fields.len().max(first.len())
        };
        match kinds.iter().position(|kind| alike(kind)) {
            Some(i) => kinds[i].push((name.clone(), v)),
            None if kinds.len() == 6 => return Vec::new(),
            None => kinds.push(vec![(name.clone(), v)]),
        }
    }
    if total >= 8 && kinds.len() * 3 <= total { kinds } else { Vec::new() }
}

fn describe_kind(items: Vec<(String, &Json)>) -> String {
    let names: Vec<&str> = items.iter().map(|(n, _)| n.as_str()).collect();
    let mut s = format!("\n- {} like {}: {}", names.len(), names[0], cut(&names.join(", "), 200));
    let rows = Rows { items, keyed: true };
    let cols = Columns::of(&rows);
    let fields: Vec<&str> = cols.names.iter().map(String::as_str).filter(|n| !n.contains("[*]")).collect();
    s += &format!("\n  fields: {}", cut(&fields.join(", "), 400));
    let rare = cols.rare(&rows, &[]);
    if !rare.is_empty() {
        s += &format!("\n  rare fields: {}", rare.join("; "));
    }
    s
}
