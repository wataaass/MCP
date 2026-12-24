//! The `read_result` tool: bounded reads of a stored result.

use crate::digest::{Hint, outline, text};
use crate::json::Json;
use crate::path;
use crate::table::{Cell, Rows, cut, lookup};
use crate::tokens;

/// Upper bound for one answer, in tokens.
const BUDGET: usize = 2000;
/// A single table cell never takes more characters than this.
const CELL_MAX: usize = 2000;

#[derive(Debug, Default, PartialEq)]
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
        "description": "Read more of a tool result that was condensed. Condensed results start with [resultlens] and give an id. Each answer holds at most about 2000 tokens and tells you how to continue. Prefer `fields` or `search` over reading everything.",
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

/// Answers a call on the stored value `root`.
pub fn read(root: &Json, args: &Args, hint: &Hint) -> Result<String, String> {
    let segs = path::parse(&args.path)?;
    let found = path::select(root, &segs).map_err(|m| missing(&args.path, &m))?;
    let collected;
    let wild = segs.contains(&path::Seg::Wild);
    let target = if wild {
        collected = Json::Arr(found.into_iter().cloned().collect());
        &collected
    } else {
        found[0]
    };
    let path = if args.path.trim().is_empty() { "$" } else { args.path.trim() };
    let page = Page { args, hint, path };

    match target {
        Json::Str(s) => {
            let lines = text::lines(s);
            let rows = page.filter(lines.len(), |i| lines[i].to_owned());
            Ok(page.write("lines", lines.len(), &rows, String::new(), |i| format!("{i}: {}", lines[i])))
        }
        v if Rows::of(v).is_some() => {
            let rows = Rows::of(v).expect("checked");
            page.rows(&rows, wild)
        }
        Json::Obj(_) if args.search.is_some() => {
            let mut leaves = Vec::new();
            collect_leaves(target, path, &mut leaves);
            let show = |i: usize| format!("{} = {}", leaves[i].0, Cell::One(leaves[i].1).render(200));
            let rows = page.filter(leaves.len(), show);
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

struct Page<'a> {
    args: &'a Args,
    hint: &'a Hint<'a>,
    path: &'a str,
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
            if used > BUDGET && at > start {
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
