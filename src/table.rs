//! Views of repeated JSON values as rows and columns.

use std::collections::HashMap;

use crate::json::Json;
use crate::path::{self, Seg};

/// Rows of an array, or of an object whose values all look alike.
pub struct Rows<'a> {
    pub items: Vec<(String, &'a Json)>,
    /// Row labels are object keys instead of indexes.
    pub keyed: bool,
}

impl<'a> Rows<'a> {
    pub fn of(v: &'a Json) -> Option<Rows<'a>> {
        match v {
            Json::Arr(a) => Some(Rows {
                items: a.iter().enumerate().map(|(i, v)| (i.to_string(), v)).collect(),
                keyed: false,
            }),
            Json::Obj(m) if is_map(m) => {
                Some(Rows { items: m.iter().map(|(k, v)| (k.clone(), v)).collect(), keyed: true })
            }
            _ => None,
        }
    }

    /// Path of one row, given the path of the whole.
    pub fn row_path(&self, base: &str, label: &str) -> String {
        if self.keyed { path::join(base, label) } else { format!("{base}[{label}]") }
    }
}

/// An object used as a dictionary: many object values that share a key.
fn is_map(m: &[(String, Json)]) -> bool {
    let Some((_, Json::Obj(first))) = m.first() else { return false };
    m.len() >= 5 && first.iter().any(|(k, _)| m.iter().all(|(_, v)| v.get(k).is_some()))
}

#[derive(Debug, Clone, PartialEq)]
pub enum Cell<'a> {
    Missing,
    One(&'a Json),
    /// Values picked out of a nested array, for columns such as `labels[*].name`.
    Many(Vec<&'a Json>),
}

impl Cell<'_> {
    pub fn is_blank(&self) -> bool {
        match self {
            Cell::Missing => true,
            Cell::One(v) => v.is_blank(),
            Cell::Many(v) => v.is_empty(),
        }
    }

    /// One-line text without column separators. Longer values are cut and say by how much.
    pub fn render(&self, max: usize) -> String {
        let text = match self {
            Cell::Missing => String::new(),
            Cell::One(v) => plain(v),
            Cell::Many(v) => format!("[{}]", v.iter().map(|v| plain(v)).collect::<Vec<_>>().join(",")),
        };
        cut(&text.replace('|', "\\|").replace('\r', "\\r").replace('\n', "\\n"), max)
    }
}

fn plain(v: &Json) -> String {
    match v {
        Json::Null => String::new(),
        Json::Str(s) if s.is_empty() => "\"\"".into(),
        Json::Str(s) => s.clone(),
        v => v.to_text(),
    }
}

pub fn cut(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((at, _)) => format!("{}…(+{})", &s[..at], s[at..].chars().count()),
        None => s.to_owned(),
    }
}

/// Value of a column named by the caller, relative to a row.
pub fn lookup<'a>(row: &'a Json, column: &str) -> Result<Cell<'a>, String> {
    if let Some(v) = row.get(column) {
        return Ok(Cell::One(v));
    }
    let segs = path::parse(column)?;
    Ok(match path::select(row, &segs) {
        Err(_) => Cell::Missing,
        Ok(v) if segs.contains(&Seg::Wild) => Cell::Many(v),
        Ok(v) => Cell::One(v[0]),
    })
}

/// All columns of all rows, nested objects flattened to `user.login`.
pub struct Columns<'a> {
    pub names: Vec<String>,
    /// `cells[column][row]`
    pub cells: Vec<Vec<Cell<'a>>>,
}

const LABEL_KEYS: [&str; 6] = ["name", "login", "title", "key", "displayName", "plain_text"];

impl<'a> Columns<'a> {
    pub fn of(rows: &Rows<'a>) -> Columns<'a> {
        let n = rows.items.len();
        let mut out = Columns { names: Vec::new(), cells: Vec::new() };
        let mut index: HashMap<String, usize> = HashMap::new();
        for (r, (_, row)) in rows.items.iter().enumerate() {
            flatten(row, String::new(), &mut |name, cell| {
                let c = *index.entry(name).or_insert_with_key(|name| {
                    out.names.push(name.clone());
                    out.cells.push(vec![Cell::Missing; n]);
                    out.names.len() - 1
                });
                out.cells[c][r] = cell;
            });
        }
        out
    }

    /// Joins columns that differ only in their first name and never share a row, such as
    /// `heading.text` and `paragraph.text`, into one more column `*.text`.
    pub fn join_variants(&mut self) {
        let mut tails: Vec<(&str, Vec<usize>)> = Vec::new();
        for (c, name) in self.names.iter().enumerate() {
            let Some((head, tail)) = name.split_once('.') else { continue };
            if head.contains('[') {
                continue;
            }
            match tails.iter_mut().find(|t| t.0 == tail) {
                Some(t) => t.1.push(c),
                None => tails.push((tail, vec![c])),
            }
        }
        let mut new = Vec::new();
        for (tail, group) in tails.iter().filter(|t| t.1.len() > 1) {
            let rows = self.cells[0].len();
            let filled = |r: usize| -> Vec<&Cell<'a>> {
                group.iter().map(|&c| &self.cells[c][r]).filter(|c| !c.is_blank()).collect()
            };
            if (0..rows).all(|r| filled(r).len() < 2) {
                let cells =
                    (0..rows).map(|r| filled(r).first().map_or(Cell::Missing, |&c| c.clone())).collect();
                new.push((format!("*.{tail}"), cells));
            }
        }
        for (name, cells) in new {
            self.names.push(name);
            self.cells.push(cells);
        }
    }

    /// Fields that only one or two of many rows have, with their values. A reader would not
    /// expect them, and could not find them in a cut summary.
    pub fn rare(&self, rows: &Rows, skip: &[usize]) -> Vec<String> {
        if rows.items.len() < 8 {
            return Vec::new();
        }
        let columns = (0..self.names.len()).filter(|c| !skip.contains(c));
        let rare = columns.filter_map(|c| {
            let mut filled = self.cells[c].iter().enumerate().filter(|(_, cell)| !cell.is_blank());
            let (first, second) = (filled.next()?, filled.next());
            let one = |(r, cell): (usize, &Cell)| format!("{} in {}", cell.render(60), rows.items[r].0);
            let scalar = matches!(first.1, Cell::One(v) if v.is_scalar());
            (scalar && filled.next().is_none()).then(|| {
                let second = second.map(|s| format!(", {}", one(s))).unwrap_or_default();
                format!("{}={}{second}", self.names[c], one(first))
            })
        });
        let rare: Vec<String> = rare.take(9).collect();
        // With this many, being rare is nothing special.
        if rare.len() > 8 { Vec::new() } else { rare }
    }
}

fn flatten<'a>(v: &'a Json, name: String, emit: &mut impl FnMut(String, Cell<'a>)) {
    match v {
        Json::Obj(m) if !m.is_empty() => {
            for (k, v) in m {
                flatten(v, path::join(&name, k), emit);
            }
        }
        Json::Arr(a) if name.is_empty() && !a.is_empty() => {
            for (i, v) in a.iter().enumerate() {
                emit(format!("[{i}]"), Cell::One(v));
            }
        }
        Json::Arr(a) => {
            let label = LABEL_KEYS
                .iter()
                .find(|k| !a.is_empty() && a.iter().all(|v| v.get(k).is_some_and(Json::is_scalar)));
            if let Some(k) = label {
                emit(format!("{name}[*].{k}"), Cell::Many(a.iter().filter_map(|v| v.get(k)).collect()));
            }
            emit(name, Cell::One(v));
        }
        _ => emit(if name.is_empty() { "$".into() } else { name }, Cell::One(v)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flattens_and_looks_up() {
        let v = Json::parse(
            r#"[{"id":1,"user":{"login":"a|b"},"labels":[{"name":"x"},{"name":"y"}]},{"id":2,"a.b":null}]"#,
        )
        .unwrap();
        let rows = Rows::of(&v).unwrap();
        let cols = Columns::of(&rows);
        assert_eq!(cols.names, ["id", "user.login", "labels[*].name", "labels", "[\"a.b\"]"]);
        for (c, name) in cols.names.iter().enumerate() {
            for (r, (_, row)) in rows.items.iter().enumerate() {
                assert_eq!(lookup(row, name).unwrap(), cols.cells[c][r], "{name} {r}");
            }
        }
        let cell = |r: usize, c: &str| lookup(rows.items[r].1, c).unwrap().render(20);
        assert_eq!(cell(0, "user.login"), "a\\|b");
        assert_eq!(cell(0, "labels[*].name"), "[x,y]");
        assert_eq!(cell(1, "a.b"), "");
        assert_eq!(cut("日本語", 2), "日本…(+1)");
    }

    #[test]
    fn variants_are_joined_and_rare_fields_found() {
        let row = |i: usize| match i {
            7 => r#"{"type":"b","b":{"text":"t7"},"odd":{"flag":"on"}}"#.to_owned(),
            i => format!(r#"{{"type":"a","a":{{"text":"t{i}"}},"by":{{"id":1}},"to":{{"id":2}}}}"#),
        };
        let v = Json::parse(&format!("[{}]", (0..9).map(row).collect::<Vec<_>>().join(","))).unwrap();
        let rows = Rows::of(&v).unwrap();
        let mut cols = Columns::of(&rows);
        assert_eq!(cols.rare(&rows, &[]), ["b.text=t7 in 7", "odd.flag=on in 7"]);
        cols.join_variants();
        assert_eq!(cols.names[5..], ["odd.flag", "*.text"][..], "{:?}", cols.names);
        for (r, (_, row)) in rows.items.iter().enumerate() {
            assert_eq!(cols.cells[6][r].render(9), format!("t{r}"));
            assert_eq!(lookup(row, "*.text").unwrap().render(9), format!("[t{r}]"));
        }
    }

    #[test]
    fn dictionaries_become_rows() {
        let v = Json::parse(r#"{"1.0":{"o":0,"v":1},"1.1":{"v":2},"1.2":{"v":3},"1.3":{"v":4},"2":{"v":5}}"#)
            .unwrap();
        let rows = Rows::of(&v).unwrap();
        assert!(rows.keyed);
        assert_eq!(rows.row_path("$", "1.0"), "$[\"1.0\"]");
        assert!(Rows::of(&Json::parse(r#"{"a":{"v":1},"b":{"w":2}}"#).unwrap()).is_none());
    }
}
