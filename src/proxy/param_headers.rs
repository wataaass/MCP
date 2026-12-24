//! `x-mcp-header`: since protocol 2026-07-28, a tool can ask for some of its arguments to be
//! repeated as HTTP headers, and servers refuse calls without them.

use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use reqwest::header::{HeaderName, HeaderValue};

use crate::json::Json;

const KEY: &str = "x-mcp-header";
/// Keywords that hold example values rather than schemas.
const VALUES: [&str; 5] = ["default", "examples", "example", "enum", "const"];

/// A header, and where its value is in the arguments.
#[derive(Debug, Clone, PartialEq)]
pub struct ParamHeader {
    pub name: HeaderName,
    path: Vec<String>,
}

/// Reads the headers a tool asks for. Clients must reject tools that do so incorrectly.
pub fn wanted(schema: &Json) -> Result<Vec<ParamHeader>, String> {
    let mut found = Vec::new();
    walk(schema, &mut Vec::new(), true, &mut found)?;
    Ok(found)
}

fn walk(
    schema: &Json,
    path: &mut Vec<String>,
    direct: bool,
    found: &mut Vec<ParamHeader>,
) -> Result<(), String> {
    let members = match schema {
        Json::Obj(m) => m,
        Json::Arr(a) => return a.iter().try_for_each(|s| walk(s, path, false, found)),
        _ => return Ok(()),
    };
    if let Some(name) = schema.get(KEY) {
        let place = path.join(".");
        if !direct || path.is_empty() {
            return Err(format!("{KEY} is not allowed at {place:?}"));
        }
        let name = name.as_str().filter(|n| !n.is_empty());
        let name = name.and_then(|n| HeaderName::try_from(format!("Mcp-Param-{n}")).ok());
        let name = name.ok_or_else(|| format!("{KEY} of {place:?} is not a header name"))?;
        if !is_primitive(schema.get("type")) {
            return Err(format!("{KEY} is not allowed for the type of {place:?}"));
        }
        if found.iter().any(|h| h.name == name) {
            return Err(format!("{KEY} of {place:?} is used twice"));
        }
        found.push(ParamHeader { name, path: path.clone() });
    }
    for (key, value) in members {
        match value {
            Json::Obj(props) if key == "properties" => {
                for (name, sub) in props {
                    path.push(name.clone());
                    walk(sub, path, direct, found)?;
                    path.pop();
                }
            }
            _ if VALUES.contains(&key.as_str()) => {}
            _ => walk(value, path, false, found)?,
        }
    }
    Ok(())
}

fn is_primitive(kind: Option<&Json>) -> bool {
    let one = |t: &Json| matches!(t.as_str(), Some("string" | "integer" | "boolean"));
    match kind {
        // Optional parameters are often declared as `["string", "null"]`.
        Some(Json::Arr(a)) => a.iter().any(one) && a.iter().all(|t| one(t) || t.as_str() == Some("null")),
        Some(t) => one(t),
        None => false,
    }
}

impl ParamHeader {
    /// The value for a call, if its arguments have one.
    pub fn value(&self, arguments: &Json) -> Option<HeaderValue> {
        match self.path.iter().try_fold(arguments, |v, key| v.get(key))? {
            Json::Str(s) => Some(encode(s)),
            Json::Num(n) => Some(encode(n)),
            Json::Bool(b) => Some(encode(if *b { "true" } else { "false" })),
            _ => None,
        }
    }
}

/// Text that a header cannot carry as it is gets wrapped as `=?base64?…?=`.
pub fn encode(text: &str) -> HeaderValue {
    let plain = text.bytes().all(|b| matches!(b, b'\t' | b' '..=b'~'))
        && text.trim_matches([' ', '\t']) == text
        && !(text.starts_with("=?base64?") && text.ends_with("?="));
    let safe = if plain { text.to_owned() } else { format!("=?base64?{}?=", BASE64_STANDARD.encode(text)) };
    HeaderValue::try_from(safe).expect("only visible ASCII is left")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_like_the_specification() {
        for (text, header) in [
            ("us-west1", "us-west1"),
            ("Hello, 世界", "=?base64?SGVsbG8sIOS4lueVjA==?="),
            (" padded ", "=?base64?IHBhZGRlZCA=?="),
            ("line1\nline2", "=?base64?bGluZTEKbGluZTI=?="),
            ("=?base64?literal?=", "=?base64?PT9iYXNlNjQ/bGl0ZXJhbD89?="),
            ("", ""),
        ] {
            assert_eq!(encode(text), header);
        }
    }

    #[test]
    fn finds_headers_and_their_values() {
        let schema = r#"{"type":"object","properties":{
            "region":{"type":"string","x-mcp-header":"Region","default":{"x-mcp-header":1}},
            "x-mcp-header":{"type":"string"},
            "opts":{"type":"object","properties":{"dry":{"type":["boolean","null"],"x-mcp-header":"Dry"},
                                                  "n":{"type":"integer","x-mcp-header":"N"}}}}}"#;
        let wanted = wanted(&Json::parse(schema).unwrap()).unwrap();
        let args = Json::parse(r#"{"region":"eu","opts":{"dry":false,"n":null}}"#).unwrap();
        let got: Vec<_> = wanted.iter().map(|h| (h.name.as_str(), h.value(&args))).collect();
        let some = |s: &'static str| Some(HeaderValue::from_static(s));
        let want =
            [("mcp-param-region", some("eu")), ("mcp-param-dry", some("false")), ("mcp-param-n", None)];
        assert_eq!(got, want);
    }

    #[test]
    fn rejects_what_the_specification_forbids() {
        for props in [
            r#"{"a":{"type":"string","x-mcp-header":""}}"#,
            r#"{"a":{"type":"string","x-mcp-header":"a b"}}"#,
            r#"{"a":{"type":"string","x-mcp-header":"a\r\nX: 1"}}"#,
            r#"{"a":{"type":"number","x-mcp-header":"A"}}"#,
            r#"{"a":{"x-mcp-header":"A"}}"#,
            r#"{"a":{"type":"string","x-mcp-header":"A"},"b":{"type":"string","x-mcp-header":"a"}}"#,
            r#"{"a":{"type":"array","items":{"type":"string","x-mcp-header":"A"}}}"#,
            r#"{"a":{"anyOf":[{"type":"string","x-mcp-header":"A"}]}}"#,
            r#"{"a":{"items":{"properties":{"b":{"type":"string","x-mcp-header":"A"}}}}}"#,
        ] {
            let schema = Json::parse(&format!(r#"{{"properties":{props}}}"#)).unwrap();
            assert!(wanted(&schema).is_err(), "{props}");
        }
    }
}
