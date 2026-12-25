//! The `read_result` tool: bounded reads of a stored result.

use crate::digest::{Hint, outline, text};
use crate::json::Json;
use crate::path;
use crate::table::{Cell, Rows, cut, lookup};
use crate::tokens;

/// Upper bound for one answer, in tokens. Paging on raises it up to `MAX_BUDGET`, because every
/// extra round trip makes the model process the whole conversation again.
const BUDGET: usize = 2000;
const MAX_BUDGET: usize = 16_000;
/// A single table cell never takes more characters than this.
const CELL_MAX: usize = 2000;

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Args {
    pub id: String,
    pub path: String,
    pub fields: Vec<String>,
    pub search: Option<String>,
    pub offset: usize,
    pub limit: Option<usize>,
}

/// Entry for `tools/list`.
pub fn definition(name: &str) -> Json {
    let text = r#"{
        "name": "",
        "description": "Read more of a tool result that was condensed. Condensed results start with [resultlens] and give an id. An answer holds about 2000 tokens, more as you page on, and tells you how to continue. Prefer `fields` or `search` over reading everything.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "id": {"type": "string", "description": "Result id from the condensed result"},
                "path": {"type": "string", "description": "Part to read, e.g. $.items, $.items[4].body or $.items[*].title. Default: $ (everything)"},
                "fields": {"type": "array", "items": {"type": "string"}, "description": "Fields to return for each row, e.g. [\"number\", \"user.login\", \"labels[*].name\"]"},
                "search": {"type": "string", "description": "Keep only rows or lines that contain this text (case-insensitive)"},
                "offset": {"type": "integer", "minimum": 0, "description": "Rows or lines to skip, counted after `search`"},
                "limit": {"type": "integer", "minimum": 1, "description": "Maximum number of rows or lines"}
            },
            "required": ["id"],
            "additionalProperties": false
        },
        "annotations": {"title": "Read condensed result", "readOnlyHint": true, "openWorldHint": false}
    }"#;
    let mut v = Json::parse(text).expect("valid literal");
    *v.get_mut("name").expect("present") = Json::str(name);
    v
}

impl Args {
    pub fn parse(v: Option<&Json>) -> Result<Args, String> {
        let Some(Json::Obj(m)) = v else { return Err("missing required argument: id".into()) };
        let mut a = Args { path: "$".into(), ..Args::default() };
        for (k, v) in m {
            let bad = |want: &str| format!("{k} must be {want}, got {}", cut(&v.to_text(), 80));
            let int = || match v {
                Json::Num(s) | Json::Str(s) => s.trim().parse::<usize>().ok(),
                _ => None,
            };
            match (k.as_str(), v) {
                (_, Json::Null) => {}
                ("id", Json::Str(s)) => a.id = s.trim().to_owned(),
                ("path", Json::Str(s)) => a.path = s.clone(),
                ("search", Json::Str(s)) => a.search = (!s.is_empty()).then(|| s.clone()),
                ("fields", Json::Arr(f)) => {
                    a.fields = f
                        .iter()
                        .map(|f| f.as_str().map(str::to_owned).ok_or_else(|| bad("an array of strings")))
                        .collect::<Result<_, _>>()?;
                }
                ("offset", _) => a.offset = int().ok_or_else(|| bad("a non-negative integer"))?,
                ("limit", _) => {
                    a.limit = Some(int().filter(|n| *n > 0).ok_or_else(|| bad("a positive integer"))?);
                }
                ("id" | "path" | "search", _) => return Err(bad("a string")),
                ("fields", _) => return Err(bad("an array of strings")),
                _ => {
                    return Err(format!("unknown argument {k}; use id, path, fields, search, offset, limit"));
                }
            }
        }
        if a.id.is_empty() { Err("missing required argument: id".into()) } else { Ok(a) }
    }
}

/// Answers a call on the stored value `root`, of which `already` tokens have been read before.
pub fn read(root: &Json, args: &Args, hint: &Hint, already: usize) -> Result<String, String> {
    let budget = if args.offset > 0 { already.clamp(BUDGET, MAX_BUDGET) } else { BUDGET };
    if let Some(args) = elsewhere(root, args) {
        return read(root, &args, hint, already);
    }
    let segs = path::parse(&args.path)?;
    let found = path::select(root, &segs).map_err(|m| missing(&args.path, &m))?;
    let path = if args.path.trim().is_empty() { "$" } else { args.path.trim() };
    let page = Page { args, hint, path, budget };
    if segs.contains(&path::Seg::Wild) {
        // Named, so that it is clear whose value each one is.
        return page.rows(&Rows { items: path::select_named(root, &segs), keyed: false }, true);
    }
    let target = found[0];

    match target {
        Json::Str(s) => {
            let lines = text::lines(s);
            let rows = page.filter(lines.len(), |i| lines[i].to_owned());
            Ok(page.write("lines", lines.len(), &rows, String::new(), |i| format!("{i}: {}", lines[i])))
        }
        v if Rows::of(v).is_some() => {
            let rows = Rows::of(v).expect("checked");
            page.rows(&rows, false)
        }
        Json::Obj(_) if args.search.is_some() => {
            let mut leaves = Vec::new();
            collect_leaves(target, path, &mut leaves);
            let whole = |i: usize| format!("{} = {}", leaves[i].0, Cell::One(leaves[i].1).render(usize::MAX));
            let query = args.search.as_deref().unwrap_or_default();
            let show = |i: usize| excerpt(&whole(i), query);
            let rows = page.filter(leaves.len(), whole);
            Ok(page.write("values", leaves.len(), &rows, String::new(), show))
        }
        Json::Obj(_) if !args.fields.is_empty() => {
            let mut out = Vec::new();
            for f in &args.fields {
                out.push((
                    f.clone(),
                    match lookup(target, f)? {
                        Cell::Missing => return Err(no_field(f, target)),
                        Cell::One(v) => v.clone(),
                        Cell::Many(v) => Json::Arr(v.into_iter().cloned().collect()),
                    },
                ));
            }
            let picked = Json::Obj(out);
            let full = picked.to_text();
            Ok(if tokens::exceeds(&full, BUDGET) {
                format!(
                    "Too large to show whole. Outline (paths are relative to {path}):\n{}",
                    outline(&picked, "", BUDGET)
                )
            } else {
                full
            })
        }
        // The model has seen an outline already and now asks for the contents.
        Json::Obj(m) if path != "$" && m.len() > 1 && tokens::exceeds(&target.to_text(), BUDGET) => {
            page.rows(&Rows { items: m.iter().map(|(k, v)| (k.clone(), v)).collect(), keyed: true }, false)
        }
        v => {
            let full = v.to_text();
            Ok(if tokens::exceeds(&full, BUDGET) {
                format!("Too large to show whole. Outline:\n{}", outline(v, path, BUDGET))
            } else {
                full
            })
        }
    }
}

/// What was meant, if the arguments fit something else better: a path such as `$.items[4:12]`, or
/// fields of the rows without the path of the rows.
fn elsewhere(root: &Json, args: &Args) -> Option<Args> {
    let path = args.path.trim();
    if let Some((rows, range)) = path.strip_suffix(']').and_then(|p| p.rsplit_once('['))
        && let Some((from, to)) = range.split_once(':')
        && args.search.is_none()
    {
        let number =
            |s: &str, default| if s.trim().is_empty() { Some(default) } else { s.trim().parse().ok() };
        let (from, to): (usize, usize) = (number(from, 0)?, number(to, usize::MAX)?);
        let left = to.checked_sub(from)?.checked_sub(args.offset).filter(|n| *n > 0)?;
        let limit = args.limit.unwrap_or(usize::MAX).min(left);
        return Some(Args {
            path: rows.to_owned(),
            offset: from.saturating_add(args.offset),
            limit: (limit < usize::MAX).then_some(limit),
            ..args.clone()
        });
    }
    if !["", "$"].contains(&path) || args.fields.is_empty() || !matches!(root, Json::Obj(_)) {
        return None;
    }
    let known = |v: &Json| args.fields.iter().all(|f| lookup(v, f).is_ok_and(|c| c != Cell::Missing));
    let (path, rows) = crate::digest::main_rows(root).filter(|(path, _)| path != "$" && !known(root))?;
    Rows::of(rows)?.items.iter().any(|(_, row)| known(row)).then(|| Args { path, ..args.clone() })
}

/// A long value cut down to what surrounds the first few matches.
fn excerpt(text: &str, query: &str) -> String {
    const MAX: usize = 300;
    const AROUND: usize = 100;
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= MAX {
        return text.to_owned();
    }
    let lower = |c: &char| c.to_lowercase().next().unwrap_or(*c);
    let (hay, query): (Vec<char>, Vec<char>) =
        (chars.iter().map(lower).collect(), query.chars().map(|c| lower(&c)).collect());
    // The start holds the path of the value.
    let mut parts = vec![(0, 60)];
    let mut found = 0;
    for (at, _) in hay.windows(query.len().max(1)).enumerate().filter(|(_, w)| **w == query[..]) {
        found += 1;
        let (from, to) = (at.saturating_sub(AROUND), (at + query.len() + AROUND).min(chars.len()));
        let last = parts.last_mut().expect("starts with one");
        if from <= last.1 {
            last.1 = last.1.max(to);
        } else if parts.len() <= 3 {
            parts.push((from, to));
        }
    }
    let mut out: Vec<String> = parts.iter().map(|&(from, to)| chars[from..to].iter().collect()).collect();
    if parts.last().is_some_and(|p| p.1 < chars.len()) {
        out.push(String::new());
    }
    format!("{} ({found} matches in {} characters)", out.join("…"), chars.len())
}

struct Page<'a> {
    args: &'a Args,
    hint: &'a Hint<'a>,
    path: &'a str,
    budget: usize,
}

impl Page<'_> {
    /// Indexes of the entries whose text matches `search`.
    fn filter(&self, n: usize, text: impl Fn(usize) -> String) -> Vec<usize> {
        match &self.args.search {
            None => (0..n).collect(),
            Some(q) => {
                let q = q.to_lowercase();
                (0..n).filter(|&i| text(i).to_lowercase().contains(&q)).collect()
            }
        }
    }

    fn rows(&self, rows: &Rows, wild: bool) -> Result<String, String> {
        let item = |i: usize| rows.items[i].1;
        let keep = self.filter(rows.items.len(), |i| match item(i) {
            Json::Str(s) => s.clone(),
            v if rows.keyed => format!("{} {}", rows.items[i].0, v.to_text()),
            v => v.to_text(),
        });
        let kind = if wild { "matches" } else { "rows" };
        let n = rows.items.len();
        if !self.args.fields.is_empty() {
            let cells = |i: usize| -> Result<Vec<Cell>, String> {
                self.args.fields.iter().map(|f| lookup(item(i), f)).collect()
            };
            for (c, f) in self.args.fields.iter().enumerate() {
                let mut found = n == 0;
                for i in 0..n {
                    found |= cells(i)?[c] != Cell::Missing;
                }
                if !found {
                    return Err(no_field(f, item(0)));
                }
            }
            let label = if rows.keyed { "key" } else { "#" };
            let header = format!("{label}|{}\n", self.args.fields.join("|"));
            return Ok(self.write(kind, n, &keep, header, |i| {
                let cells = cells(i).unwrap_or_default();
                let cells: Vec<String> = cells.iter().map(|c| c.render(CELL_MAX)).collect();
                format!("{}|{}", rows.items[i].0, cells.join("|"))
            }));
        }
        Ok(self.write(kind, n, &keep, String::new(), |i| {
            let label = &rows.items[i].0;
            let full = item(i).to_text();
            if !tokens::exceeds(&full, BUDGET * 3 / 4) {
                return format!("{label}: {full}");
            }
            if wild {
                return format!("{label}: {}", cut(&full, CELL_MAX));
            }
            let at = rows.row_path(self.path, label);
            format!("{label}: too large to show whole. Outline:\n{}", outline(item(i), &at, BUDGET / 2))
        }))
    }

    /// Writes entries from `offset` until the limit or the budget is reached, at least one.
    fn write(
        &self,
        kind: &str,
        total: usize,
        keep: &[usize],
        header: String,
        show: impl Fn(usize) -> String,
    ) -> String {
        let start = self.args.offset;
        let end = self.args.limit.map_or(keep.len(), |l| start.saturating_add(l).min(keep.len()));
        let mut body = header;
        let mut used = tokens::count(&body);
        let mut at = start;
        while at < end {
            let line = show(keep[at]) + "\n";
            used += tokens::count(&line);
            if used > self.budget && at > start {
                break;
            }
            body += &line;
            at += 1;
        }
        let matched = match &self.args.search {
            Some(q) => format!(" matching {q:?} (of {total})"),
            None => String::new(),
        };
        let range = if at > start {
            format!("{start}-{} of {}", at - 1, keep.len())
        } else {
            format!("none of {}", keep.len())
        };
        let mut out = format!("{}: {kind} {range}{matched}\n{body}", self.path);
        if at < keep.len() && at > start {
            let mut extra = Vec::new();
            if !self.args.fields.is_empty() {
                extra.push(("fields", Json::Arr(self.args.fields.iter().map(Json::str).collect())));
            }
            if let Some(q) = &self.args.search {
                extra.push(("search", Json::str(q)));
            }
            extra.push(("offset", Json::Num(at.to_string())));
            if let Some(l) = self.args.limit {
                extra.push(("limit", Json::Num(l.to_string())));
            }
            out += &format!("next: {}", self.hint.call(self.path, extra));
        } else {
            out += "(end)";
        }
        out
    }
}

fn collect_leaves<'a>(v: &'a Json, path: &str, out: &mut Vec<(String, &'a Json)>) {
    match v {
        Json::Obj(m) if !m.is_empty() => {
            m.iter().for_each(|(k, v)| collect_leaves(v, &path::join(path, k), out));
        }
        Json::Arr(a) if !a.is_empty() => {
            a.iter().enumerate().for_each(|(i, v)| collect_leaves(v, &format!("{path}[{i}]"), out));
        }
        v => out.push((path.to_owned(), v)),
    }
}

fn missing(path: &str, m: &path::Missing) -> String {
    format!("nothing at {path}: segment {} does not exist. {}", m.depth + 1, contents(m.at))
}

fn no_field(field: &str, row: &Json) -> String {
    format!("no field {field:?} here. {}", contents(row))
}

fn contents(v: &Json) -> String {
    match v {
        Json::Obj(m) => {
            let keys: Vec<&str> = m.iter().map(|(k, _)| k.as_str()).collect();
            format!("Available keys: {}", cut(&keys.join(", "), 600))
        }
        Json::Arr(a) => format!("That level is an array of {} items; use [N] or [*]", a.len()),
        v => format!("That level is a plain value: {}", cut(&v.to_text(), 80)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HINT: Hint = Hint { reader: "read_result", id: "r1" };

    fn ask(root: &Json, args: &str) -> Result<String, String> {
        read(root, &Args::parse(Json::parse(args).as_ref())?, &HINT, 0)
    }

    fn table(n: usize) -> Json {
        let rows: Vec<String> = (0..n)
            .map(|i| {
                format!(
                    r#"{{"id":{i},"name":"Item {i}","tags":[{{"name":"t{}"}}],"note":"{}"}}"#,
                    i % 3,
                    "x y ".repeat(20)
                )
            })
            .collect();
        Json::parse(&format!(r#"{{"items":[{}],"info":{{"a":{{"b":"Needle"}}}}}}"#, rows.join(","))).unwrap()
    }

    /// Follows `next:` until the end and returns every answer.
    fn follow(root: &Json, first: &str) -> Vec<String> {
        let mut out = vec![ask(root, first).unwrap()];
        while let Some((_, call)) = out.last().unwrap().split_once("\nnext: read_result(") {
            let args = call.strip_suffix(')').unwrap().to_owned();
            out.push(ask(root, &args).unwrap());
            assert!(out.len() < 1000, "paging never ends");
        }
        out
    }

    #[test]
    fn paging_visits_every_row_once_within_budget() {
        let t = table(500);
        for args in [
            r#"{"id":"r1","path":"$.items"}"#,
            r#"{"id":"r1","path":"$.items","fields":["id","name"],"limit":7}"#,
        ] {
            let pages = follow(&t, args);
            let mut seen = Vec::new();
            for p in &pages {
                assert!(tokens::count(p) < BUDGET + 200, "{}", tokens::count(p));
                let label = |l: &str| l.split([':', '|']).next().and_then(|n| n.parse::<usize>().ok());
                seen.extend(p.lines().filter_map(label));
            }
            assert_eq!(seen, (0..500).collect::<Vec<_>>());
        }
    }

    #[test]
    fn pages_grow_while_paging_on() {
        let t = table(500);
        let size = |args: &str, already| {
            let args = Args::parse(Json::parse(args).as_ref()).unwrap();
            tokens::count(&read(&t, &args, &HINT, already).unwrap())
        };
        let next = r#"{"id":"r1","path":"$.items","offset":5}"#;
        assert!(size(next, 500) < 2200);
        assert!((5000..6200).contains(&size(next, 6000)));
        assert!(size(next, 90_000) < 16_200);
        assert!(size(r#"{"id":"r1","path":"$.items"}"#, 90_000) < 2200, "a new read starts small");
    }

    #[test]
    fn paging_text_loses_nothing() {
        let text = format!("start\n\n{}\n{}end", "long line ".repeat(3000), "日本語の行\n".repeat(800));
        let pages = follow(&Json::str(&text), r#"{"id":"r1"}"#);
        let mut got = String::new();
        for l in pages.iter().flat_map(|p| p.lines()) {
            if let Some((n, rest)) = l.split_once(": ")
                && n.parse::<usize>().is_ok()
            {
                got += rest;
            }
        }
        assert_eq!(got, text.replace('\n', ""));
    }

    #[test]
    fn selects_fields_and_searches() {
        let t = table(30);
        let r = ask(&t, r#"{"id":"r1","path":"$.items","search":"item 2","fields":["name","tags[*].name"]}"#)
            .unwrap();
        assert!(r.starts_with("$.items: rows 0-10 of 11 matching \"item 2\" (of 30)\n#|name|tags[*].name\n2|Item 2|[t2]\n20|"), "{r}");
        assert_eq!(
            ask(&t, r#"{"id":"r1","search":"needle"}"#).unwrap(),
            "$: values 0-0 of 1 matching \"needle\" (of 121)\n$.info.a.b = Needle\n(end)"
        );
        assert_eq!(
            ask(&t, r#"{"id":"r1","path":"$.info","fields":["a.b"]}"#).unwrap(),
            r#"{"a.b":"Needle"}"#
        );
        assert_eq!(ask(&t, r#"{"id":"r1","path":"$.items[-1].id"}"#).unwrap(), "29");
        let r = ask(&t, r#"{"id":"r1","path":"$.items[*].name","offset":28}"#).unwrap();
        assert!(r.contains("matches 28-29 of 30") && r.contains("29: \"Item 29\""), "{r}");
        // It must be clear whose value a match is.
        let v =
            Json::parse(r#"{"s":{"a":{"env":{"X":1}},"b":{"env":{}},"c.d":{"env":{"X":[5,6]}}}}"#).unwrap();
        let r = ask(&v, r#"{"id":"r1","path":"$.s[*].env.X"}"#).unwrap();
        assert!(r.contains("\na: 1\nc.d: [5,6]\n"), "{r}");
        let r = ask(&v, r#"{"id":"r1","path":"$.s[*].env.X[*]"}"#).unwrap();
        assert!(r.contains("\nc.d.0: 5\nc.d.1: 6\n"), "{r}");
        let r = ask(&t, r#"{"id":"r1","path":"$.items","offset":99}"#).unwrap();
        assert!(r.contains("none of 30"), "{r}");
    }

    #[test]
    fn search_looks_at_whole_values() {
        let long = format!("{}The limit is 250 MB. {}", "Some words. ".repeat(90), "More words. ".repeat(90));
        let v =
            Json::parse(&format!(r#"{{"q":"x","pages":[{{"title":"A","text":"{long}"}},{{"title":"B"}}]}}"#));
        let r = ask(&v.unwrap(), r#"{"id":"r1","search":"250 mb"}"#).unwrap();
        assert!(r.contains("values 0-0 of 1") && r.contains("$.pages[0].text = "), "{r}");
        assert!(r.contains("…") && r.contains("The limit is 250 MB. More") && r.len() < 600, "{r}");
    }

    #[test]
    fn understands_what_was_meant() {
        let t = table(30);
        let rows = ask(&t, r#"{"id":"r1","path":"$.items","fields":["name"]}"#).unwrap();
        assert_eq!(ask(&t, r#"{"id":"r1","fields":["name"]}"#).unwrap(), rows);
        let some = ask(&t, r#"{"id":"r1","path":"$.items","fields":["id"],"offset":4,"limit":3}"#).unwrap();
        assert_eq!(ask(&t, r#"{"id":"r1","path":"$.items[4:7]","fields":["id"]}"#).unwrap(), some);
        assert!(some.contains("\n4|4\n5|5\n6|6\n"), "{some}");
        assert!(ask(&t, r#"{"id":"r1","path":"$.items[28:]"}"#).unwrap().contains("rows 28-29 of 30"));
        assert!(ask(&t, r#"{"id":"r1","path":"$.items[-2:]"}"#).unwrap_err().contains("[N], [*]"));
        assert!(ask(&t, r#"{"id":"r1","fields":["nam"]}"#).unwrap_err().contains("Available keys"));
    }

    #[test]
    fn a_large_object_can_be_read_page_by_page() {
        let service = |i: usize| match i % 2 {
            0 => format!(r#""s{i}":{{"image":"image number {i}","ports":[{i}]}}"#),
            _ => format!(r#""s{i}":{{"extends":"base number {i}"}}"#),
        };
        let all: Vec<String> = (0..400).map(service).collect();
        let v = Json::parse(&format!(r#"{{"services":{{{}}}}}"#, all.join(","))).unwrap();
        let pages = follow(&v, r#"{"id":"r1","path":"$.services"}"#);
        for i in 0..400 {
            let row = format!("\ns{i}: {{");
            assert_eq!(pages.iter().filter(|p| p.contains(&row)).count(), 1, "s{i}");
        }
    }

    #[test]
    fn a_huge_row_still_makes_progress() {
        let big = "word ".repeat(20_000);
        let v =
            Json::parse(&format!(r#"[{{"id":1,"body":"{big}"}},{{"id":2,"body":"s"}},{{"id":3}}]"#)).unwrap();
        let pages = follow(&v, r#"{"id":"r1"}"#);
        assert!(pages[0].contains("$[0].body: text"), "{}", pages[0]);
        assert!(pages.last().unwrap().contains(r#"2: {"id":3}"#));
        let r = ask(&v, r#"{"id":"r1","fields":["body"]}"#).unwrap();
        assert!(r.contains("…(+98000)"), "{r}");
    }

    #[test]
    fn explains_mistakes() {
        let t = table(3);
        for (args, want) in [
            (r#"{"path":"$"}"#, "missing required argument: id"),
            (r#"{"id":"r1","filter":"x"}"#, "unknown argument filter"),
            (r#"{"id":"r1","offset":-1}"#, "offset must be a non-negative integer"),
            (r#"{"id":"r1","path":"$.item"}"#, "Available keys: items, info"),
            (r#"{"id":"r1","path":"$.items.name"}"#, "use [N] or [*]"),
            (r#"{"id":"r1","path":"$.items","fields":["nam"]}"#, "Available keys: id, name, tags, note"),
        ] {
            let e = ask(&t, args).unwrap_err();
            assert!(e.contains(want), "{args}: {e}");
        }
        assert!(ask(&t, r#"{"id":"r1","path":"$.items","limit":"2"}"#).unwrap().contains("rows 0-1 of 3"));
    }
}
