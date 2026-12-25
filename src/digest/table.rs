//! Digest of a list of similar items: as many rows as fit, in only the most telling columns.

use std::collections::{HashMap, HashSet};

use super::Hint;
use crate::json::Json;
use crate::table::{Cell, Columns, Rows, cut};
use crate::tokens;

const MAX_COLUMNS: usize = 10;
const MIN_SCORE: f64 = 0.8;
const CELL_MAX: usize = 80;
/// Widths to try for a column of prose when there is room.
const PROSE_WIDTHS: [usize; 4] = [600, 300, 200, 120];

pub fn digest(root: &Json, path: &str, rows: &Rows, hint: &Hint, budget: usize) -> String {
    let mut cols = Columns::of(rows);
    let n = rows.items.len();
    let fields = cols.names.len();
    let same = constants(&cols, n);
    let about = describe_constants(&cols, &same);
    cols.join_variants();

    let mut out = context(root, path);
    let spent = tokens::count(&out) + tokens::count(&about) + 150;
    let plan = plan(&cols, budget.saturating_sub(spent));
    let picked: Vec<usize> = plan.iter().map(|p| p.0).collect();
    out += &format!("{path}: {n} rows, {fields} fields. Showing {} fields.\n", picked.len());
    out += &about;
    let label = if rows.keyed { "key" } else { "#" };
    let header = |i: &usize| if cols.names[*i] == "$" { "value" } else { &cols.names[*i] };
    out += &format!("{label}|{}\n", picked.iter().map(header).collect::<Vec<_>>().join("|"));

    let told = [picked.as_slice(), &same].concat();
    let mut rest = others(&cols, &told);
    let rare = cols.rare(rows, &told);
    if !rare.is_empty() {
        rest += &format!("Rare fields: {}\n", rare.join("; "));
    }
    let mut used = tokens::count(&out) + tokens::count(&rest);
    let mut shown = 0;
    let mut clipped = false;
    for (r, (label, _)) in rows.items.iter().enumerate() {
        let cells: Vec<String> = plan.iter().map(|&(c, width)| cols.cells[c][r].render(width)).collect();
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
    if n < 2 {
        return Vec::new();
    }
    let mut found: Vec<usize> = (0..cols.names.len()).filter(same).collect();
    found.sort_by_key(|&c| depth(&cols.names[c]));
    found.truncate(12);
    found
}

fn describe_constants(cols: &Columns, same: &[usize]) -> String {
    if same.is_empty() {
        return String::new();
    }
    let parts: Vec<String> =
        same.iter().map(|&c| format!("{}={}", cols.names[c], cols.cells[c][0].render(40))).collect();
    format!("Same in all rows: {}\n", parts.join(", "))
}

/// The columns to show and how wide. The most telling ones come first; if every row fits, the
/// room left goes to the start of the prose, a link and long ids.
fn plan(cols: &Columns, budget: usize) -> Vec<(usize, usize)> {
    let mut core = pick(cols);
    let prose = prose(cols, &core);
    let telling = prose.is_some() || core.iter().any(|&c| speaks(&cols.cells[c]));
    // Long ids cost much and tell little, unless there is nothing else to tell rows apart by.
    let ids: Vec<usize> = core.iter().copied().filter(|&c| telling && opaque(&cols.cells[c])).collect();
    core.retain(|c| !ids.contains(c));
    let mut extra = Vec::new();
    match prose {
        Some(prose) if !core.iter().any(|&c| speaks(&cols.cells[c])) => core.push(prose),
        c => extra.extend(c),
    }
    extra.extend(main_link(cols));
    extra.extend(&ids);

    let cost = |c: usize, width: usize| -> usize {
        cols.cells[c].iter().map(|cell| tokens::count(&cell.render(width)) + 1).sum()
    };
    // Counting is slow, and with this many rows there is no room anyway.
    let rows = cols.cells.first().map_or(0, Vec::len);
    let mut plan: Vec<(usize, usize)> = core.iter().map(|&c| (c, CELL_MAX)).collect();
    if rows * (core.len() + 1) < budget {
        let mut used = rows * 2 + core.iter().map(|&c| cost(c, CELL_MAX)).sum::<usize>();
        for c in extra {
            let more = cost(c, CELL_MAX);
            if used + more <= budget {
                used += more;
                plan.push((c, CELL_MAX));
            }
        }
        if let Some(p) = plan.iter_mut().find(|p| Some(p.0) == prose) {
            let room = (budget + cost(p.0, CELL_MAX)).saturating_sub(used);
            p.1 = PROSE_WIDTHS.into_iter().find(|&w| cost(p.0, w) <= room).unwrap_or(CELL_MAX);
        }
    }
    if plan.is_empty() {
        plan.extend(ids.iter().map(|&c| (c, CELL_MAX)));
    }
    // Prose last, so that the short values stay easy to find.
    plan.sort_unstable_by_key(|p| (Some(p.0) == prose, p.0));
    plan
}

/// The column that says most about a row in words.
fn prose(cols: &Columns, core: &[usize]) -> Option<usize> {
    const NAMES: [&str; 8] =
        ["snippet", "summary", "description", "excerpt", "message", "content", "text", "body"];
    // Not every language puts spaces between words.
    let worded = |c: &&Cell| c.render(200).contains(|c: char| c == ' ' || !c.is_ascii());
    let rank = |c: usize| {
        let cells = &cols.cells[c];
        let filled = cells.iter().filter(|c| !c.is_blank()).count();
        let nested = |c: &Cell| matches!(c, Cell::One(v) if !v.is_scalar() && !v.is_blank());
        if core.contains(&c) || filled * 2 < cells.len() || cells.iter().any(nested) || !speaks(cells) {
            return None;
        }
        if cells.iter().filter(worded).count() * 2 < filled {
            return None;
        }
        let length = cells.iter().map(|c| c.render(1000).chars().count()).sum::<usize>() / filled;
        let last = words(&cols.names[c]).pop().unwrap_or_default();
        let name = NAMES.iter().position(|n| *n == last).unwrap_or(NAMES.len());
        // `*.text` covers more rows than `paragraph.text`.
        let gaps = cells.len() - filled;
        (length >= 20).then_some((depth(&cols.names[c]), gaps, name, usize::MAX - length))
    };
    (0..cols.names.len()).filter_map(|c| Some((rank(c)?, c))).min().map(|(_, c)| c)
}

/// Whether the cells hold words that tell the rows apart.
fn speaks(cells: &[Cell]) -> bool {
    let text = |c: &&Cell| match c {
        Cell::One(Json::Str(s)) => s.starts_with(char::is_alphabetic) || s.contains(' '),
        Cell::Many(v) => v.iter().any(|v| matches!(v, Json::Str(s) if s.contains(' '))),
        _ => false,
    };
    let texts: Vec<String> = cells.iter().filter(text).map(|c| c.render(200)).collect();
    let distinct: HashSet<&String> = texts.iter().collect();
    distinct.len() * 2 > cells.len() && !opaque(cells) && !cells.iter().all(|c| c.is_blank() || link(c))
}

/// Long random identifiers, such as UUIDs.
fn opaque(cells: &[Cell]) -> bool {
    let uuid = |s: &str| s.len() == 36 && s.split('-').map(str::len).eq([8, 4, 4, 4, 12]);
    let id = |c: &Cell| match c {
        Cell::One(Json::Str(s)) => {
            uuid(s)
                || s.len() >= 20
                    && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
                    && s.bytes().filter(u8::is_ascii_digit).count() * 6 >= s.len()
        }
        _ => false,
    };
    cells.iter().any(id) && cells.iter().all(|c| c.is_blank() || id(c))
}

/// The address of each row for people, not one of an API or a picture.
fn main_link(cols: &Columns) -> Option<usize> {
    const NAMES: [&str; 6] = ["html_url", "permalink", "web_url", "url", "link", "href"];
    let all_links = |c: &usize| cols.cells[*c].iter().all(link);
    NAMES.iter().find_map(|name| cols.names.iter().position(|n| n == name).filter(all_links))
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
    let depth = depth(name) as f64;
    let last = words(name).pop().unwrap_or_default();
    // `user.id` adds little next to `user.login`.
    let bonus = match last.as_str() {
        "id" if depth > 0.0 => -0.5,
        w if TELLING.contains(&w) => 1.5,
        _ => 0.0,
    };
    bonus + filled + 0.5 * spread - 0.6 * depth - length / 120.0
}

fn depth(name: &str) -> usize {
    name.replace("[*].", "").matches('.').count()
}

fn link(c: &Cell) -> bool {
    matches!(c, Cell::One(Json::Str(s)) if s.starts_with("http://") || s.starts_with("https://"))
}

/// Opaque identifiers that say nothing to a reader.
fn noise(name: &str) -> bool {
    let last = name.rsplit('.').next().unwrap_or(name).to_ascii_lowercase();
    ["nodeid", "etag", "gravatar_id", "cursor"].contains(&last.as_str())
        || last.ends_with("node_id")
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
        if told.contains(&c) || name.contains("[*]") || name.starts_with("*.") {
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
