//! Digest of a list of similar items: as many rows as fit, in only the most telling columns.

use std::collections::{HashMap, HashSet};

use super::Hint;
use crate::json::Json;
use crate::table::{Cell, Columns, Rows, cut};
use crate::tokens;

const MAX_COLUMNS: usize = 10;
const MIN_SCORE: f64 = 0.8;
const CELL_MAX: usize = 80;

pub fn digest(root: &Json, path: &str, rows: &Rows, hint: &Hint, budget: usize) -> String {
    let cols = Columns::of(rows);
    let n = rows.items.len();
    let picked = pick(&cols);

    let mut out = context(root, path);
    out += &format!("{path}: {n} rows, {} fields. Showing {} fields.\n", cols.names.len(), picked.len());
    let same = constants(&cols, n);
    out += &describe_constants(&cols, &same);
    let label = if rows.keyed { "key" } else { "#" };
    let header = |i: &usize| if cols.names[*i] == "$" { "value" } else { &cols.names[*i] };
    out += &format!("{label}|{}\n", picked.iter().map(header).collect::<Vec<_>>().join("|"));

    let rest = others(&cols, &[picked.as_slice(), &same].concat());
    let mut used = tokens::count(&out) + tokens::count(&rest);
    let mut shown = 0;
    let mut clipped = false;
    for (r, (label, _)) in rows.items.iter().enumerate() {
        let cells: Vec<String> = picked.iter().map(|&c| cols.cells[c][r].render(CELL_MAX)).collect();
        let line = format!("{label}|{}\n", cells.join("|"));
        used += tokens::count(&line);
        if used > budget && shown > 0 {
            break;
        }
        clipped |= line.contains("…(+");
        out += &line;
        shown += 1;
    }
    if clipped {
        out += "Values ending in …(+N) are cut by N characters.\n";
    }
    out += &rest;
    if shown < n {
        // Without `fields` the next page would hold whole rows, which costs far more.
        let fields = Json::Arr(picked.iter().map(|&c| Json::str(&cols.names[c])).collect());
        out += &format!(
            "Rows {shown}-{} not shown. next: {}",
            n - 1,
            hint.call(path, vec![("fields", fields), ("offset", Json::Num(shown.to_string()))])
        );
    } else {
        out += "All rows shown.";
    }
    out
}

/// Whatever sits next to the list, such as a total count or a page cursor.
fn context(root: &Json, path: &str) -> String {
    let Json::Obj(m) = root else { return String::new() };
    if path == "$" {
        return String::new();
    }
    let holds_rows = |k: &str| {
        path.strip_prefix(&crate::path::join("$", k))
            .is_some_and(|r| r.is_empty() || r.starts_with(['.', '[']))
    };
    let parts: Vec<String> = m
        .iter()
        .filter(|(k, _)| !holds_rows(k))
        .map(|(k, v)| format!("{k}={}", cut(&v.to_text(), 200)))
        .collect();
    if parts.is_empty() { String::new() } else { format!("$: {}\n", cut(&parts.join("; "), 800)) }
}

/// Columns that hold the same value in every row.
fn constants(cols: &Columns, n: usize) -> Vec<usize> {
    let same = |c: &usize| {
        let cells = &cols.cells[*c];
        cells.iter().all(|x| *x == cells[0])
            && !cells[0].is_blank()
            && !matches!(cells[0], Cell::One(v) if !v.is_scalar())
            && !link(&cells[0])
            && !noise(&cols.names[*c])
    };
    if n < 2 { Vec::new() } else { (0..cols.names.len()).filter(same).take(12).collect() }
}

fn describe_constants(cols: &Columns, same: &[usize]) -> String {
    if same.is_empty() {
        return String::new();
    }
    let parts: Vec<String> =
        same.iter().map(|&c| format!("{}={}", cols.names[c], cols.cells[c][0].render(40))).collect();
    format!("Same in all rows: {}\n", parts.join(", "))
}

fn pick(cols: &Columns) -> Vec<usize> {
    let mut scored: Vec<(f64, usize)> =
        (0..cols.names.len()).map(|c| (score(&cols.names[c], &cols.cells[c]), c)).collect();
    scored.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
    let mut picked: Vec<usize> = Vec::new();
    for (s, c) in scored {
        if picked.len() == MAX_COLUMNS || (s < MIN_SCORE && !picked.is_empty()) {
            break;
        }
        if !picked.iter().any(|&p| cols.cells[p] == cols.cells[c]) {
            picked.push(c);
        }
    }
    picked.sort_unstable();
    picked
}

fn score(name: &str, cells: &[Cell]) -> f64 {
    const TELLING: [&str; 27] = [
        "id",
        "number",
        "key",
        "name",
        "title",
        "state",
        "status",
        "type",
        "language",
        "login",
        "email",
        "count",
        "total",
        "date",
        "at",
        "time",
        "version",
        "description",
        "summary",
        "priority",
        "level",
        "path",
        "price",
        "amount",
        "message",
        "assignee",
        "author",
    ];
    let n = cells.len() as f64;
    let texts: Vec<String> = cells.iter().map(|c| c.render(usize::MAX)).collect();
    let distinct: HashSet<&str> = texts.iter().map(String::as_str).collect();
    let nested = |c: &Cell| matches!(c, Cell::One(v) if !v.is_scalar() && !v.is_blank());
    if (distinct.len() == 1 && cells.len() > 1)
        || noise(name)
        || cells.iter().any(nested)
        || cells.iter().all(|c| c.is_blank() || link(c))
    {
        return -1.0;
    }
    let filled = cells.iter().filter(|c| !c.is_blank()).count() as f64 / n;
    let mut freq: HashMap<&str, f64> = HashMap::new();
    texts.iter().for_each(|t| *freq.entry(t).or_default() += 1.0);
    // Sum over sorted counts so that rounding, and with it the choice, never depends on hash order.
    let mut counts: Vec<f64> = freq.into_values().collect();
    counts.sort_by(f64::total_cmp);
    let entropy = -counts.iter().map(|k| k / n * (k / n).ln()).sum::<f64>();
    let spread = if n > 1.0 { entropy / n.ln() } else { 1.0 };
    let length = texts.iter().map(|t| t.chars().count()).sum::<usize>() as f64 / n;
    let depth = name.replace("[*].", "").matches('.').count() as f64;
    let last = words(name).pop().unwrap_or_default();
    // `user.id` adds little next to `user.login`.
    let bonus = match last.as_str() {
        "id" if depth > 0.0 => -0.5,
        w if TELLING.contains(&w) => 1.5,
        _ => 0.0,
    };
    bonus + filled + 0.5 * spread - 0.6 * depth - length / 120.0
}

fn link(c: &Cell) -> bool {
    matches!(c, Cell::One(Json::Str(s)) if s.starts_with("http://") || s.starts_with("https://"))
}

/// Opaque identifiers that say nothing to a reader.
fn noise(name: &str) -> bool {
    let last = name.rsplit('.').next().unwrap_or(name).to_ascii_lowercase();
    ["node_id", "nodeid", "etag", "gravatar_id", "cursor"].contains(&last.as_str())
        || last.ends_with("_hash")
        || (last == "sha" && name.contains('.'))
}

/// Lowercase words of the last path segment; handles `created_at` and `createdAt`.
fn words(name: &str) -> Vec<String> {
    let last = name.rsplit('.').next().unwrap_or(name);
    let mut out = vec![String::new()];
    let mut lower = false;
    for c in last.chars() {
        if !c.is_alphanumeric() || (c.is_uppercase() && lower) {
            out.push(String::new());
        }
        if c.is_alphanumeric() {
            out.last_mut().expect("never empty").extend(c.to_lowercase());
        }
        lower = c.is_lowercase() || c.is_numeric();
    }
    out.retain(|w| !w.is_empty());
    out
}

/// Names of the fields left out, nested ones grouped as `user.*(17)`.
fn others(cols: &Columns, told: &[usize]) -> String {
    // (first segment, first full name, count)
    let mut groups: Vec<(&str, &str, usize)> = Vec::new();
    for (c, name) in cols.names.iter().enumerate() {
        if told.contains(&c) || name.contains("[*]") {
            continue;
        }
        let head = if name.starts_with('[') { name } else { name.split('.').next().unwrap_or(name) };
        match groups.iter_mut().find(|g| g.0 == head) {
            Some(g) => g.2 += 1,
            None => groups.push((head, name, 1)),
        }
    }
    if groups.is_empty() {
        return String::new();
    }
    let names: Vec<String> = groups
        .iter()
        .map(|&(head, name, n)| if n == 1 { name.to_owned() } else { format!("{head}.*({n})") })
        .collect();
    format!("Other fields: {}\n", cut(&names.join(", "), 900))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_names() {
        assert_eq!(words("user.createdAt"), ["created", "at"]);
        assert_eq!(words("html_url"), ["html", "url"]);
        assert_eq!(words("ID"), ["id"]);
    }
}
