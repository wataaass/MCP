//! Shows a server's tools as a short list of names, for clients that would otherwise send every
//! definition to the model with every request.

use crate::json::Json;
use crate::tokens;

pub const DESCRIBE: &str = "describe_tools";
pub const CALL_READ: &str = "call_read_tool";
pub const CALL: &str = "call_tool";

/// Definitions up to this many tokens are not worth the extra step.
const MIN: usize = 2000;
/// Above this many tokens, the list has names only.
const MAX_LIST: usize = 2500;
/// Tools that can be described at once, as a single definition can have a thousand tokens.
const MAX_NAMES: usize = 10;

#[derive(Default)]
pub struct Lazy {
    /// Definitions as the server sent them, without those that the policy blocks.
    tools: Vec<Json>,
    /// Names whose arguments the model has seen.
    described: Vec<String>,
    /// The server has so few tools that the client got them as they are.
    direct: bool,
}

/// A call to one of the tools above, translated.
pub enum Action {
    Answer(Result<String, String>),
    /// Call this tool of the server with these arguments.
    Call(String, Json),
}

impl Lazy {
    pub fn clear(&mut self) {
        self.tools.clear();
    }

    pub fn add(&mut self, tools: &mut Vec<Json>) {
        self.tools.append(tools);
    }

    /// What the client gets to see instead of the tools added so far.
    pub fn listing(&mut self) -> Vec<Json> {
        let size: usize = self.tools.iter().map(|t| tokens::count(&t.to_text())).sum();
        self.direct = size <= MIN;
        if self.direct {
            return self.tools.clone();
        }
        let (read, write): (Vec<_>, Vec<_>) = self.tools.iter().partition(|t| is_read_only(t));
        let mut out = vec![describe_definition(&read, &write)];
        if !read.is_empty() {
            out.push(call_definition(
                CALL_READ,
                "Call a read-only tool of this server. Other tools are refused.",
                r#"{"readOnlyHint": true}"#,
            ));
        }
        if !write.is_empty() {
            out.push(call_definition(
                CALL,
                "Call any tool of this server, including those that change something.",
                r#"{"readOnlyHint": false, "destructiveHint": true}"#,
            ));
        }
        out
    }

    /// `None` if this is an ordinary call.
    pub fn translate(&mut self, tool: &str, arguments: Option<&Json>, reader: &str) -> Option<Action> {
        if self.direct || ![DESCRIBE, CALL_READ, CALL].contains(&tool) {
            return None;
        }
        Some(match tool {
            DESCRIBE => Action::Answer(self.describe(arguments)),
            _ => self.call(tool, arguments, reader).unwrap_or_else(|why| Action::Answer(Err(why))),
        })
    }

    fn describe(&mut self, arguments: Option<&Json>) -> Result<String, String> {
        let names: Vec<String> = match arguments.and_then(|a| a.get("names")) {
            Some(Json::Arr(v)) => v.iter().filter_map(Json::as_str).map(str::to_owned).collect(),
            Some(Json::Str(name)) => vec![name.clone()],
            _ => Vec::new(),
        };
        if names.is_empty() || names.len() > MAX_NAMES {
            return Err(format!("`names` must be a list of 1 to {MAX_NAMES} tool names"));
        }
        let mut out = Vec::new();
        for name in &names {
            out.push(match self.find(name) {
                Some(tool) => describe(name, tool),
                None => unknown(name),
            });
        }
        if names.iter().all(|n| self.find(n).is_none()) {
            return Err(out.join("\n"));
        }
        self.described.extend(names);
        Ok(out.join("\n\n"))
    }

    fn call(&self, through: &str, arguments: Option<&Json>, reader: &str) -> Result<Action, String> {
        let get = |key: &str| arguments.and_then(|a| a.get(key));
        let name = get("name").and_then(Json::as_str).ok_or("missing required argument: name")?;
        if let Some(tool) = self.find(name) {
            if through == CALL_READ && !is_read_only(tool) {
                return Err(format!("the server does not mark {name:?} as read-only; use {CALL} for it"));
            }
        } else if through == CALL_READ && name != reader {
            return Err(unknown(name));
        }
        let arguments = match get("arguments") {
            None | Some(Json::Null) => Json::Obj(Vec::new()),
            Some(v @ Json::Obj(_)) => v.clone(),
            // Some models write nested objects as text.
            Some(Json::Str(s)) => (Json::parse(s).filter(|v| matches!(v, Json::Obj(_))))
                .ok_or("`arguments` must be an object with the arguments of the tool")?,
            Some(_) => return Err("`arguments` must be an object with the arguments of the tool".into()),
        };
        Ok(Action::Call(name.to_owned(), arguments))
    }

    /// The definition, if the model has not seen it. It may have guessed the arguments.
    pub fn help(&mut self, name: &str) -> Option<String> {
        if self.direct || self.described.iter().any(|n| n == name) {
            return None;
        }
        let text = describe(name, self.find(name)?);
        self.described.push(name.to_owned());
        Some(text)
    }

    fn find(&self, name: &str) -> Option<&Json> {
        self.tools.iter().find(|t| name_of(t) == name)
    }
}

pub fn is_read_only(tool: &Json) -> bool {
    tool.get("annotations").and_then(|a| a.get("readOnlyHint")) == Some(&Json::Bool(true))
}

fn name_of(tool: &Json) -> &str {
    tool.get("name").and_then(Json::as_str).unwrap_or_default()
}

fn unknown(name: &str) -> String {
    format!("there is no tool {name:?}; {DESCRIBE} lists all names")
}

fn describe(name: &str, tool: &Json) -> String {
    let through = if is_read_only(tool) { CALL_READ } else { CALL };
    let text = tool.get("description").and_then(Json::as_str).unwrap_or_default().trim();
    let schema = tool.get("inputSchema").map(Json::to_text).unwrap_or_default();
    format!(
        "## {name}\nHow to run it: {through} with {{\"name\": \"{name}\", \"arguments\": {{...}}}}\n\
         {text}\nSchema of `arguments`: {schema}"
    )
}

/// The first sentence of a description.
fn summary(tool: &Json) -> String {
    let text = tool.get("description").and_then(Json::as_str).unwrap_or_default().trim();
    let line = text.lines().next().unwrap_or_default();
    let sentence = line.split_once(". ").map_or(line, |(first, _)| first);
    let sentence = sentence.trim_end_matches('.');
    if sentence.len() <= 100 {
        return sentence.to_owned();
    }
    let short = &sentence[..tokens::floor_boundary(sentence, 100)];
    format!("{}…", short.rsplit_once(' ').map_or(short, |(words, _)| words))
}

fn describe_definition(read: &[&Json], write: &[&Json]) -> Json {
    let list = |with_summary: bool| {
        let mut out = String::from("Names of the tools to describe.");
        for (through, tools) in [(CALL_READ, read), (CALL, write)] {
            if tools.is_empty() {
                continue;
            }
            out += &format!("\n\nTo be run with {through}:");
            for tool in tools {
                let about = if with_summary { summary(tool) } else { String::new() };
                let gap = if about.is_empty() { "" } else { ": " };
                out += &format!("\n- {}{gap}{about}", name_of(tool));
            }
        }
        out
    };
    let mut names = list(true);
    if tokens::exceeds(&names, MAX_LIST) {
        names = list(false);
    }
    // The list is not in the description of the tool, as some clients cut that short.
    let text = r#"{
        "name": "",
        "description": "Show what tools of this server do and which arguments they take. All tools are listed at the parameter `names`. Use this before you call a tool for the first time.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "names": {"type": "array", "items": {"type": "string"}, "minItems": 1, "maxItems": 0, "description": ""}
            },
            "required": ["names"],
            "additionalProperties": false
        },
        "annotations": {"readOnlyHint": true, "openWorldHint": false}
    }"#;
    let mut v = Json::parse(text).expect("valid literal");
    *v.get_mut("name").expect("present") = Json::str(DESCRIBE);
    let schema = v.get_mut("inputSchema").and_then(|s| s.get_mut("properties"));
    let param = schema.and_then(|p| p.get_mut("names")).expect("present");
    *param.get_mut("maxItems").expect("present") = Json::Num(MAX_NAMES.to_string());
    *param.get_mut("description").expect("present") = Json::Str(names);
    v
}

fn call_definition(name: &str, about: &str, annotations: &str) -> Json {
    let text = r#"{
        "name": "",
        "description": "",
        "inputSchema": {
            "type": "object",
            "properties": {
                "name": {"type": "string", "description": "Tool name, as listed by describe_tools"},
                "arguments": {"type": "object", "description": "Arguments of that tool, as shown by describe_tools", "additionalProperties": true}
            },
            "required": ["name", "arguments"],
            "additionalProperties": false
        },
        "annotations": null
    }"#;
    let mut v = Json::parse(text).expect("valid literal");
    *v.get_mut("name").expect("present") = Json::str(name);
    *v.get_mut("description").expect("present") = Json::str(about);
    *v.get_mut("annotations").expect("present") = Json::parse(annotations).expect("valid literal");
    v
}
