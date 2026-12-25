//! Turns an oversized result into a short summary that says what is there and how to get it.

mod outline;
mod table;
pub mod text;

use crate::json::Json;
use crate::table::Rows;
use crate::tokens;

pub use outline::outline;

const BUDGET: usize = 1500;

/// Summary of `root`, which the caller has stored under `id`.
pub fn digest(root: &Json, reader: &str, id: &str, total: usize) -> String {
    let body = body(root, &Hint { reader, id });
    format!(
        "[resultlens] This result was condensed from ~{} tokens. Full copy: id {id:?}. \
         Get any omitted part with {reader} (path, fields, search, offset, limit).\n{body}",
        tokens::human(total),
    )
}

/// Writes calls the model can copy.
pub struct Hint<'a> {
    pub reader: &'a str,
    pub id: &'a str,
}

impl Hint<'_> {
    pub fn call(&self, path: &str, extra: Vec<(&str, Json)>) -> String {
        let mut args = vec![("id".to_owned(), Json::str(self.id))];
        if path != "$" {
            args.push(("path".into(), Json::str(path)));
        }
        args.extend(extra.into_iter().map(|(k, v)| (k.to_owned(), v)));
        format!("{}({})", self.reader, Json::Obj(args).to_text())
    }

    pub fn from(&self, path: &str, offset: usize) -> String {
        self.call(path, vec![("offset", Json::Num(offset.to_string()))])
    }
}

fn body(root: &Json, hint: &Hint) -> String {
    let total = size(root);
    if let Some((path, s)) = dominant_text(root) {
        let rest = if path == "$" { String::new() } else { outline(root, "$", BUDGET / 3) + "\n" };
        return rest + &text::digest(s, &path, hint, BUDGET);
    }
    if let Some((path, v)) = main_rows(root)
        && size(v) * 2 >= total
        && let Some(rows) = Rows::of(v)
    {
        return table::digest(root, &path, &rows, hint, BUDGET);
    }
    outline(root, "$", BUDGET)
}

fn size(v: &Json) -> usize {
    match v {
        Json::Null => 4,
        Json::Bool(_) => 5,
        Json::Num(n) => n.len(),
        Json::Str(s) => s.len() + 2,
        Json::Arr(a) => 2 + a.iter().map(|v| size(v) + 1).sum::<usize>(),
        Json::Obj(m) => 2 + m.iter().map(|(k, v)| k.len() + size(v) + 4).sum::<usize>(),
    }
}

/// A single string that makes up most of the value, such as a file body.
pub fn dominant_text(root: &Json) -> Option<(String, &str)> {
    let mut best = ("$".to_owned(), "");
    longest(root, "$", &mut best);
    (best.1.len() * 10 >= size(root) * 6).then_some(best)
}

fn longest<'a>(v: &'a Json, path: &str, best: &mut (String, &'a str)) {
    match v {
        Json::Str(s) if s.len() > best.1.len() => *best = (path.to_owned(), s),
        Json::Arr(a) => a.iter().enumerate().for_each(|(i, v)| longest(v, &format!("{path}[{i}]"), best)),
        Json::Obj(m) => {
            m.iter().for_each(|(k, v)| longest(v, &crate::path::join(path, k), best));
        }
        _ => {}
    }
}

/// The largest list of three or more similar items, looking only through objects and
/// one-element arrays so that its path stays simple.
pub fn main_rows(root: &Json) -> Option<(String, &Json)> {
    let mut best: Option<(String, &Json, usize)> = None;
    let mut stack = vec![("$".to_owned(), root)];
    while let Some((path, v)) = stack.pop() {
        let uniform = |a: &[Json]| {
            a.len() >= 3
                && (a.iter().all(|v| matches!(v, Json::Obj(_)))
                    || a.iter().all(|v| matches!(v, Json::Arr(_)))
                    || a.iter().all(Json::is_scalar))
        };
        let is_rows = match v {
            Json::Arr(a) => uniform(a),
            Json::Obj(_) => Rows::of(v).is_some(),
            _ => false,
        };
        if is_rows {
            let n = size(v);
            if best.as_ref().is_none_or(|b| n > b.2) {
                best = Some((path, v, n));
            }
            continue;
        }
        match v {
            Json::Obj(m) => {
                stack.extend(m.iter().map(|(k, v)| (crate::path::join(&path, k), v)));
            }
            Json::Arr(a) if a.len() == 1 => stack.push((format!("{path}[0]"), &a[0])),
            _ => {}
        }
    }
    best.map(|(p, v, _)| (p, v))
}

#[cfg(test)]
mod tests;
