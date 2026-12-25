//! The small path language of `read_result`: `$.items[4].labels[*].name`, `$["odd key"]`.

use crate::json::{Json, write_str};

#[derive(Debug, Clone, PartialEq)]
pub enum Seg {
    Key(String),
    /// Negative counts from the end.
    Index(i64),
    Wild,
}

pub fn parse(path: &str) -> Result<Vec<Seg>, String> {
    let p = path.trim();
    let b = p.as_bytes();
    let mut i = usize::from(p.starts_with('$'));
    let mut out = Vec::new();
    while i < b.len() {
        match b[i] {
            b'.' => i += 1,
            b'[' => {
                let quoted = matches!(b.get(i + 1), Some(b'"' | b'\''));
                let end = if quoted { close_quoted(p, i + 1) } else { p[i..].find(']').map(|e| i + e) }
                    .ok_or_else(|| format!("unclosed '[' in path {p:?}"))?;
                let inner = p[i + 1..end].trim();
                out.push(if inner == "*" {
                    Seg::Wild
                } else if quoted {
                    Seg::Key(unquote(inner))
                } else {
                    Seg::Index(inner.parse().map_err(|_| {
                        format!("unsupported [{inner}] in path {p:?}; use [N], [*] or [\"key\"]")
                    })?)
                });
                i = end + 1;
            }
            _ => {
                let end = p[i..].find(['.', '[']).map_or(p.len(), |e| i + e);
                let k = &p[i..end];
                out.push(if k == "*" { Seg::Wild } else { Seg::Key(k.to_owned()) });
                i = end;
            }
        }
    }
    Ok(out)
}

/// Position of the `]` that follows the quoted key opening at `start`.
fn close_quoted(p: &str, start: usize) -> Option<usize> {
    let b = p.as_bytes();
    let q = b[start];
    let mut i = start + 1;
    while i < b.len() {
        match b[i] {
            b'\\' => i += 2,
            c if c == q => return (b.get(i + 1) == Some(&b']')).then_some(i + 1),
            _ => i += 1,
        }
    }
    None
}

fn unquote(s: &str) -> String {
    if s.starts_with('"') {
        serde_json::from_str(s).unwrap_or_else(|_| s.trim_matches('"').to_owned())
    } else {
        s[1..s.len() - 1].replace("\\'", "'")
    }
}

/// Appends a key to a path, quoting it when needed.
pub fn join(base: &str, key: &str) -> String {
    let plain = !key.is_empty()
        && !key.contains(|c: char| c.is_whitespace() || c.is_control() || ".[]\"'$*|,".contains(c));
    if plain {
        if base.is_empty() { key.to_owned() } else { format!("{base}.{key}") }
    } else {
        let mut s = format!("{base}[");
        write_str(key, &mut s);
        s.push(']');
        s
    }
}

pub struct Missing<'a> {
    /// Deepest value that exists.
    pub at: &'a Json,
    /// Number of segments that matched.
    pub depth: usize,
}

/// Every value the path matches. More than one only when it contains `[*]`.
pub fn select<'a>(root: &'a Json, segs: &[Seg]) -> Result<Vec<&'a Json>, Missing<'a>> {
    let mut cur = vec![root];
    for (depth, seg) in segs.iter().enumerate() {
        let next: Vec<&Json> = cur.iter().flat_map(|v| step(v, seg)).collect();
        if next.is_empty() {
            return Err(Missing { at: cur[0], depth });
        }
        cur = next;
    }
    Ok(cur)
}

/// Like `select` for paths with `[*]`: every value, named by what the wildcards stood for.
pub fn select_named<'a>(root: &'a Json, segs: &[Seg]) -> Vec<(String, &'a Json)> {
    let mut cur = vec![(String::new(), root)];
    for seg in segs {
        let mut next = Vec::new();
        for (name, v) in cur {
            let name = |part: &str| if name.is_empty() { part.to_owned() } else { format!("{name}.{part}") };
            match (v, seg) {
                (Json::Arr(a), Seg::Wild) => {
                    next.extend(a.iter().enumerate().map(|(i, v)| (name(&i.to_string()), v)));
                }
                (Json::Obj(m), Seg::Wild) => next.extend(m.iter().map(|(k, v)| (name(k), v))),
                _ => next
                    .extend(step(v, seg).into_iter().map(|v| (name("").trim_end_matches('.').to_owned(), v))),
            }
        }
        cur = next;
    }
    cur
}

fn step<'a>(v: &'a Json, seg: &Seg) -> Vec<&'a Json> {
    match (v, seg) {
        (Json::Obj(_), Seg::Key(k)) => v.get(k).into_iter().collect(),
        (Json::Arr(a), Seg::Index(i)) => {
            let i = if *i < 0 { a.len() as i64 + i } else { *i };
            usize::try_from(i).ok().and_then(|i| a.get(i)).into_iter().collect()
        }
        (Json::Arr(a), Seg::Wild) => a.iter().collect(),
        (Json::Obj(m), Seg::Wild) => m.iter().map(|(_, v)| v).collect(),
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_selects() {
        let v = Json::parse(r#"{"items":[{"a":{"b c":1}},{"a":{"b c":2}}],"x.y":{"q\"]":3}}"#).unwrap();
        let get = |p: &str| {
            select(&v, &parse(p).unwrap())
                .map(|r| r.iter().map(|j| j.to_text()).collect::<Vec<_>>().join(" "))
                .unwrap_or_else(|m| format!("missing at {}", m.depth))
        };
        assert_eq!(get("$.items[0].a[\"b c\"]"), "1");
        assert_eq!(get("items[*].a['b c']"), "1 2");
        assert_eq!(get("items.*.a"), r#"{"b c":1} {"b c":2}"#);
        assert_eq!(get("$.items[-1].a"), r#"{"b c":2}"#);
        assert_eq!(get("$.items[9]"), "missing at 1");
        let odd = join(&join("$", "x.y"), "q\"]");
        assert_eq!(get(&odd), "3");
        assert_eq!(get("$"), v.to_text());
        assert!(parse("$.a[?(@.x>1)]").is_err());
        assert!(parse("$.a[1").is_err());
        assert!(parse("$[\"a").is_err());
    }
}
