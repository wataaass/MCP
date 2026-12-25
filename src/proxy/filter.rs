//! Decides, message by message, what passes through untouched and what is rewritten.
//!
//! Client and server negotiate with each other directly; only these things are changed:
//! `tools/list` results gain `read_result`, calls to `read_result` are answered here,
//! oversized `tools/call` results are condensed, and tools the policy blocks can neither be
//! seen nor called. In lazy mode, the tools are also behind a few others (see `lazy`).
//! Everything else keeps its exact bytes.

use std::collections::HashMap;

use serde::Deserialize;
use serde_json::value::RawValue;

use super::lazy::{self, Action, Lazy};
use crate::config::Config;
use crate::digest::{self, Hint, digest};
use crate::json::Json;
use crate::read_result::{self, Args};
use crate::stats::Event;
use crate::store::Store;
use crate::table::cut;
use crate::tokens;

const READER: &str = "read_result";
/// Used instead if the server already has a tool called `read_result`.
const READER_ALT: &str = "resultlens_read_result";

/// Documents are often needed whole, so they are left alone up to this many times the threshold.
const TEXT_FACTOR: f64 = 2.5;
/// A digest larger than this share of the original is not worth an extra call.
const MAX_RATIO: f64 = 0.6;
/// Text next to a structured value stays if it has at most this many tokens.
const SIDE_TEXT: usize = 300;

#[derive(Deserialize)]
struct Envelope<'a> {
    #[serde(borrow)]
    id: Option<&'a RawValue>,
    method: Option<String>,
    #[serde(borrow)]
    params: Option<&'a RawValue>,
    #[serde(borrow)]
    result: Option<&'a RawValue>,
}

enum Pending {
    List { first_page: bool },
    Call { tool: String },
}

pub enum FromClient {
    /// Send the original line to the server.
    Forward,
    /// Send this line to the server instead.
    Send(String),
    /// Send this line back to the client; the server never sees the request.
    Reply(String),
    /// Send nothing to anyone.
    Drop,
}

pub struct Filter {
    name: String,
    config: Config,
    store: Store,
    pending: HashMap<String, Pending>,
    reader: &'static str,
    /// Tools the client was shown in the current listing.
    listed: usize,
    /// Every tool the server has listed, and whether it is marked read-only.
    known: HashMap<String, bool>,
    /// Used if the settings ask for it.
    lazy: Lazy,
    events: Vec<Event>,
    warnings: Vec<String>,
    /// Warnings given so far, so that each is shown once.
    warned: Vec<String>,
}

impl Filter {
    pub fn new(name: &str, config: Config) -> Filter {
        Filter {
            name: name.to_owned(),
            config,
            store: Store::new(name),
            pending: HashMap::new(),
            reader: READER,
            listed: 0,
            known: HashMap::new(),
            lazy: Lazy::default(),
            events: Vec::new(),
            warnings: Vec::new(),
            warned: Vec::new(),
        }
    }

    /// What happened since the last call, for statistics.
    pub fn take_events(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.events)
    }

    /// Messages for the person who set this up.
    pub fn take_warnings(&mut self) -> Vec<String> {
        std::mem::take(&mut self.warnings)
    }

    pub fn from_client(&mut self, line: &[u8]) -> FromClient {
        let msg = std::str::from_utf8(line).ok().and_then(|l| serde_json::from_str::<Envelope>(l).ok());
        let Some(msg) = msg else {
            // Batches and malformed lines are for the server to answer, unless they could
            // carry a call past the policy.
            if self.config.policy.is_active() && !line.trim_ascii().is_empty() {
                return FromClient::Reply(REFUSED.to_owned());
            }
            return FromClient::Forward;
        };
        let params = || msg.params.and_then(|p| Json::parse(p.get()));
        match (msg.method.as_deref(), msg.id) {
            (Some("tools/list"), Some(id)) => {
                let first_page = params().is_none_or(|p| p.get("cursor").is_none_or(Json::is_blank));
                self.pending.insert(id.get().to_owned(), Pending::List { first_page });
            }
            (Some("tools/call"), id) => {
                let mut params = params().unwrap_or(Json::Null);
                let mut tool = params.get("name").and_then(Json::as_str).unwrap_or_default().to_owned();
                if tool == self.reader {
                    return id.map_or(FromClient::Drop, |id| FromClient::Reply(self.read(id.get(), &params)));
                }
                let action = if self.config.lazy {
                    self.lazy.translate(&tool, params.get("arguments"), self.reader)
                } else {
                    None
                };
                let translated = action.is_some();
                match action {
                    Some(Action::Answer(answer)) => {
                        return id.map_or(FromClient::Drop, |id| {
                            FromClient::Reply(response(id.get(), &tool_result(&params, answer)))
                        });
                    }
                    Some(Action::Call(name, arguments)) => {
                        retarget(&mut params, &name, arguments);
                        if name == self.reader {
                            // Meant to be called directly, but it is clear what is wanted.
                            return id.map_or(FromClient::Drop, |id| {
                                FromClient::Reply(self.read(id.get(), &params))
                            });
                        }
                        tool = name;
                    }
                    None => {}
                }
                if let Err(why) = self.allowed(&tool, &params) {
                    self.event(|| Event::Blocked { tool: tool.clone() });
                    let text = format!(
                        "resultlens blocked {tool:?}: {why}. This is a setting of the user; \
                         do not try to work around it."
                    );
                    return id.map_or(FromClient::Drop, |id| {
                        FromClient::Reply(response(id.get(), &tool_result(&params, Err(text))))
                    });
                }
                if let Some(id) = id {
                    self.pending.insert(id.get().to_owned(), Pending::Call { tool });
                }
                if translated && let Some(new) = with_params(line, params) {
                    return FromClient::Send(new);
                }
            }
            (Some("notifications/cancelled"), _) => {
                if let Some(id) = params().as_ref().and_then(|p| p.get("requestId")) {
                    self.pending.remove(&id.to_text());
                }
            }
            _ => {}
        }
        FromClient::Forward
    }

    fn allowed(&self, tool: &str, params: &Json) -> Result<(), String> {
        if !self.config.policy.is_active() {
            return Ok(());
        }
        // With a repeated key, the server might read a different name than we do.
        let names = match params {
            Json::Obj(m) => m.iter().filter(|(k, _)| k == "name").count(),
            _ => 0,
        };
        if names != 1 {
            return Err("the call does not name exactly one tool".into());
        }
        self.config.policy.check(&self.name, tool, self.known.get(tool).copied())
    }

    fn event(&mut self, event: impl FnOnce() -> Event) {
        if self.config.stats {
            self.events.push(event());
        }
    }

    /// Returns the replacement for a line from the server, or `None` to pass it on as it is.
    pub fn from_server(&mut self, line: &str) -> Option<String> {
        if self.pending.is_empty() {
            return None;
        }
        let msg: Envelope = serde_json::from_str(line).ok()?;
        if msg.method.is_some() {
            return None;
        }
        let id = msg.id?.get();
        let pending = self.pending.remove(id)?;
        let mut result = Json::parse(msg.result?.get())?;
        match pending {
            Pending::List { first_page } => self.edit_list(&mut result, first_page)?,
            Pending::Call { tool } => self.finish_call(&mut result, &tool)?,
        }
        Some(response(id, &result))
    }

    fn edit_list(&mut self, result: &mut Json, first_page: bool) -> Option<()> {
        let last_page = result.get("nextCursor").is_none_or(Json::is_blank);
        let Some(Json::Arr(tools)) = result.get_mut("tools") else { return None };
        if first_page {
            self.listed = 0;
            self.reader = READER;
        }
        tools.retain_mut(|t| {
            let Some(name) = t.get("name").and_then(Json::as_str).map(str::to_owned) else { return true };
            let read_only = lazy::is_read_only(t);
            self.known.insert(name.clone(), read_only);
            if name == READER {
                self.reader = READER_ALT;
            }
            if self.config.compresses(&self.name, &name) {
                // Servers must return data that fits `outputSchema`, and a digest does not.
                t.remove("outputSchema");
            }
            self.config.policy.check(&self.name, &name, Some(read_only)).is_ok()
        });
        self.listed += tools.len();
        if self.config.lazy {
            if first_page {
                self.lazy.clear();
            }
            self.lazy.add(tools); // which leaves nothing on this page
            if last_page {
                *tools = self.lazy.listing();
            }
        }
        if last_page && self.listed > 0 {
            tools.push(read_result::definition(self.reader));
        }
        if last_page {
            self.warn_unused_rules();
        }
        Some(())
    }

    /// A rule that matches nothing is probably misspelled.
    fn warn_unused_rules(&mut self) {
        let policy = &self.config.policy;
        for p in policy.deny.iter().chain(&policy.allow) {
            if p.is_for(&self.name) && !self.known.keys().any(|t| p.matches(&self.name, t)) {
                let text = format!("the policy rule {:?} matches no tool of {:?}", p.as_str(), self.name);
                if !self.warned.contains(&text) {
                    self.warned.push(text.clone());
                    self.warnings.push(text);
                }
            }
        }
    }

    fn finish_call(&mut self, result: &mut Json, tool: &str) -> Option<()> {
        let complete = result.get("resultType").is_none_or(|t| t.as_str() == Some("complete"));
        if !complete {
            return None;
        }
        let before = if self.config.stats { visible_text(result) } else { String::new() };
        let failed = result.get("isError") == Some(&Json::Bool(true));
        let edited = if failed {
            self.explain(result, tool)
        } else if !self.config.compresses(&self.name, tool) {
            None
        } else {
            self.edit_call(result, tool)
        };
        self.event(|| {
            let tool = tool.to_owned();
            match edited {
                Some(()) if !failed => Event::Condensed {
                    tool,
                    original: tokens::count(&before),
                    sent: tokens::count(&visible_text(result)),
                },
                _ => Event::Unchanged { tool, text: before },
            }
        });
        edited
    }

    /// In lazy mode, a call can fail because the model never saw which arguments to use.
    fn explain(&mut self, result: &mut Json, tool: &str) -> Option<()> {
        if !self.config.lazy {
            return None;
        }
        let Some(Json::Arr(blocks)) = result.get_mut("content") else { return None };
        blocks.push(text_block(self.lazy.help(tool)?));
        Some(())
    }

    fn edit_call(&mut self, result: &mut Json, tool: &str) -> Option<()> {
        // Clients such as Claude Code show the model `structuredContent` and ignore the text
        // when both are present, so the structured value decides.
        if let Some(sc) = result.get("structuredContent").filter(|v| **v != Json::Null) {
            let sc = sc.clone();
            let text = self.condense(&sc.to_text(), tool)?;
            let mut blocks = vec![text_block(text)];
            if let Some(Json::Arr(old)) = result.get("content") {
                blocks.extend(old.iter().filter(|b| !is_copy(b, &sc)).cloned());
            }
            for b in &mut blocks[1..] {
                self.shelve(b, tool);
            }
            result.remove("structuredContent");
            match result.get_mut("content") {
                Some(c) => *c = Json::Arr(blocks),
                None => {
                    let Json::Obj(m) = result else { return None };
                    m.push(("content".into(), Json::Arr(blocks)));
                }
            }
            return Some(());
        }
        let Some(Json::Arr(blocks)) = result.get_mut("content") else { return None };
        let mut changed = false;
        for b in blocks {
            changed |= self.condense_block(b, tool);
        }
        changed.then_some(())
    }

    fn condense_block(&mut self, block: &mut Json, tool: &str) -> bool {
        let Some(text) = block_text(block) else { return false };
        let Some(new) = self.condense(text, tool) else { return false };
        if let Some(t) = block.get_mut("text") {
            *t = Json::Str(new);
        }
        true
    }

    /// Replaces a long text that comes with a structured value by a note. It is most likely the
    /// same content in another format, and could cost more than the digest saves.
    fn shelve(&mut self, block: &mut Json, tool: &str) {
        let Some(text) = block_text(block).filter(|t| tokens::exceeds(t, SIDE_TEXT)) else { return };
        let (id, total) = (self.store.next_id(), tokens::count(text));
        let note = format!(
            "[resultlens] The server also sent this as text (~{} tokens), starting with {:?}. \
             Full copy: id \"{id}\", to be read with {}.",
            tokens::human(total),
            cut(text.trim_start(), 80),
            self.reader
        );
        let value = Json::parse(text).filter(|v| !v.is_scalar()).unwrap_or_else(|| Json::str(text));
        self.store.insert(tool, value, text.len(), total);
        if let Some(t) = block.get_mut("text") {
            *t = Json::Str(note);
        }
    }

    /// Shorter text for `text`, or `None` if it should stay as it is.
    fn condense(&mut self, text: &str, tool: &str) -> Option<String> {
        let threshold = self.config.threshold_tokens;
        if !tokens::exceeds(text, threshold) || !self.store.should_condense(tool) {
            return None;
        }
        let parsed = Json::parse(text).filter(|v| !v.is_scalar());
        let compact = parsed.as_ref().map(Json::to_text);
        let is_text = parsed.as_ref().is_none_or(|v| digest::dominant_text(v).is_some());
        let limit = if is_text { (threshold as f64 * TEXT_FACTOR) as usize } else { threshold };

        // Dropping indentation alone may be enough, and loses nothing.
        let shorter = compact.filter(|c| c.len() < text.len());
        let best = shorter.as_deref().unwrap_or(text);
        let total = tokens::count(best);
        if total <= limit {
            return shorter;
        }
        let root = parsed.unwrap_or_else(|| Json::str(text));
        let id = self.store.next_id();
        let out = digest(&root, self.reader, &id, total);
        if tokens::count(&out) as f64 > total as f64 * MAX_RATIO {
            return shorter;
        }
        self.store.insert(tool, root, best.len(), total);
        Some(out)
    }

    fn read(&mut self, request_id: &str, params: &Json) -> String {
        let answer = Args::parse(params.get("arguments")).and_then(|args| {
            let (root, already) = self.store.get(&args.id).ok_or_else(|| {
                format!(
                    "no stored result {:?}: it expired, or the proxy was restarted. \
                     Results are kept in memory for up to an hour. Call the original tool again \
                     only if repeating it is safe.",
                    args.id
                )
            })?;
            let text = read_result::read(&root, &args, &Hint { reader: self.reader, id: &args.id }, already)?;
            let sent = tokens::count(&text);
            if let Some(tool) = self.store.record_read(&args.id, sent) {
                self.event(|| Event::Read { tool, sent });
            }
            Ok(text)
        });
        response(request_id, &tool_result(params, answer))
    }
}

/// Answer to batches and unreadable lines while a policy is active.
const REFUSED: &str = r#"{"jsonrpc":"2.0","id":null,"error":{"code":-32600,"message":"resultlens refuses batches and malformed messages while a policy is active"}}"#;

/// A result made here rather than by the server.
fn tool_result(params: &Json, answer: Result<String, String>) -> Json {
    let failed = answer.is_err();
    let mut result = Vec::new();
    // Protocol 2026-07-28 puts its version in every request and requires `resultType`.
    let version = "io.modelcontextprotocol/protocolVersion";
    if params.get("_meta").is_some_and(|m| m.get(version).is_some()) {
        result.push(("resultType".to_owned(), Json::str("complete")));
    }
    result.push(("content".into(), Json::Arr(vec![text_block(answer.unwrap_or_else(|e| e))])));
    if failed {
        result.push(("isError".into(), Json::Bool(true)));
    }
    Json::Obj(result)
}

/// Turns the parameters of a call into those for another tool.
fn retarget(params: &mut Json, name: &str, arguments: Json) {
    if let Json::Obj(m) = params {
        m.retain(|(k, _)| k != "name" && k != "arguments");
        m.push(("name".into(), Json::str(name)));
        m.push(("arguments".into(), arguments));
    }
}

/// The same request with other parameters.
fn with_params(line: &[u8], params: Json) -> Option<String> {
    let mut msg = Json::parse(std::str::from_utf8(line).ok()?)?;
    *msg.get_mut("params")? = params;
    Some(msg.to_text())
}

/// What a model gets to read: the structured value if there is one, otherwise the text blocks.
fn visible_text(result: &Json) -> String {
    if let Some(sc) = result.get("structuredContent").filter(|v| **v != Json::Null) {
        return sc.to_text();
    }
    match result.get("content") {
        Some(Json::Arr(blocks)) => blocks.iter().filter_map(block_text).collect::<Vec<_>>().join("\n"),
        _ => String::new(),
    }
}

fn response(id: &str, result: &Json) -> String {
    let mut out = format!(r#"{{"jsonrpc":"2.0","id":{id},"result":"#);
    result.write(&mut out);
    out.push('}');
    out
}

fn text_block(text: String) -> Json {
    Json::Obj(vec![("type".into(), Json::str("text")), ("text".into(), Json::Str(text))])
}

fn block_text(block: &Json) -> Option<&str> {
    let is_text = block.get("type").and_then(Json::as_str) == Some("text");
    block.get("text").and_then(Json::as_str).filter(|_| is_text)
}

/// Whether a text block only repeats the structured value.
fn is_copy(block: &Json, structured: &Json) -> bool {
    block_text(block).and_then(Json::parse).is_some_and(|v| v == *structured)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIST: &str = r#"{"jsonrpc":"2.0","id":"a","method":"tools/list"}"#;

    fn filter(threshold: usize) -> Filter {
        with(&format!("threshold_tokens = {threshold}"))
    }

    fn with(config: &str) -> Filter {
        Filter::new("x", Config::parse(config).unwrap())
    }

    fn call(f: &mut Filter, tool: &str, result: &str) -> Option<String> {
        let req =
            format!(r#"{{"id":7,"method":"tools/call","params":{{"name":"{tool}","arguments":{{}}}}}}"#);
        assert!(matches!(f.from_client(req.as_bytes()), FromClient::Forward));
        f.from_server(&format!(r#"{{"id":7,"result":{result}}}"#))
    }

    fn rows(n: usize, space: &str) -> String {
        let row = |i| format!(r#"{{"id":{i},{space}"name":"Item {i}",{space}"note":"some words here {i}"}}"#);
        format!("[{}]", (0..n).map(row).collect::<Vec<_>>().join(&format!(",{space}")))
    }

    fn block(text: &str) -> String {
        Json::Obj(vec![("content".into(), Json::Arr(vec![text_block(text.into())]))]).to_text()
    }

    #[test]
    fn steps_aside_when_the_server_has_the_same_tool_name() {
        let mut f = filter(100);
        assert!(matches!(f.from_client(LIST.as_bytes()), FromClient::Forward));
        let out = f.from_server(r#"{"id":"a","result":{"tools":[{"name":"read_result"}]}}"#).unwrap();
        assert!(out.contains(r#""name":"resultlens_read_result""#), "{out}");
        assert!(call(&mut f, "read_result", &block("hi")).is_none(), "the server's own tool still works");
        let out = call(&mut f, "t", &block(&rows(300, ""))).unwrap();
        assert!(out.contains("next: resultlens_read_result("), "{out}");
    }

    #[test]
    fn leaves_servers_without_tools_alone() {
        let mut f = filter(100);
        assert!(matches!(f.from_client(LIST.as_bytes()), FromClient::Forward));
        assert_eq!(
            f.from_server(r#"{"id":"a","result":{"tools":[]}}"#).unwrap(),
            r#"{"jsonrpc":"2.0","id":"a","result":{"tools":[]}}"#
        );
        assert!(matches!(f.from_client(LIST.as_bytes()), FromClient::Forward));
        assert!(f.from_server(r#"{"id":"a","error":{"code":-32601,"message":"no"}}"#).is_none());
    }

    #[test]
    fn dropping_indentation_can_be_enough() {
        let mut f = filter(1000);
        let pretty = rows(40, "\n                    \t \t \t ");
        assert!(tokens::count(&pretty) > 1000 && tokens::count(&rows(40, "")) < 1000);
        let out = call(&mut f, "t", &block(&pretty)).unwrap();
        assert_eq!(out, format!(r#"{{"jsonrpc":"2.0","id":7,"result":{}}}"#, block(&rows(40, ""))));
    }

    #[test]
    fn plain_text_gets_a_higher_limit() {
        let mut f = filter(1000);
        let text = |n: usize| (0..n).map(|i| format!("line number {i}\n")).collect::<String>();
        assert!(call(&mut f, "t", &block(&text(400))).is_none());
        assert!(call(&mut f, "t", &block(&text(4000))).unwrap().contains("text, 4000 lines"));
    }

    #[test]
    fn stops_condensing_a_tool_that_is_always_read_in_full() {
        let mut f = filter(1000);
        let data = block(&rows(300, ""));
        for _ in 0..2 {
            let out = call(&mut f, "t", &data).unwrap();
            let id = out.split("id \\\"").nth(1).unwrap().split('\\').next().unwrap().to_owned();
            for offset in (0..300).step_by(50) {
                let req = format!(
                    r#"{{"id":8,"method":"tools/call","params":{{"name":"read_result","arguments":{{"id":"{id}","offset":{offset}}}}}}}"#
                );
                assert!(
                    matches!(f.from_client(req.as_bytes()), FromClient::Reply(r) if !r.contains("isError"))
                );
            }
        }
        assert!(call(&mut f, "t", &data).is_none());
        assert!(call(&mut f, "other", &data).is_some());
    }

    #[test]
    fn ignores_noise_and_forgets_cancelled_calls() {
        let mut f = filter(100);
        for line in ["", "not json", "[]", r#"[{"id":1,"method":"tools/call"}]"#, r#"{"id":1}"#] {
            assert!(matches!(f.from_client(line.as_bytes()), FromClient::Forward));
            assert!(f.from_server(line).is_none());
        }
        let _ = f.from_client(br#"{"id":7,"method":"tools/call","params":{"name":"t"}}"#);
        let _ = f.from_client(br#"{"method":"notifications/cancelled","params":{"requestId":7}}"#);
        assert!(f.pending.is_empty());
    }

    const TOOLS: &str = r#"{"id":"a","result":{"tools":[
        {"name":"get","outputSchema":{},"annotations":{"readOnlyHint":true}},
        {"name":"raw","outputSchema":{},"annotations":{"readOnlyHint":true}},
        {"name":"update","annotations":{"readOnlyHint":false}},
        {"name":"delete_all","annotations":{"readOnlyHint":true}},
        {"name":"create"}]}}"#;

    /// Names shown to the client.
    fn list(f: &mut Filter) -> Vec<String> {
        assert!(matches!(f.from_client(LIST.as_bytes()), FromClient::Forward));
        let out = Json::parse(&f.from_server(&TOOLS.replace('\n', "")).unwrap()).unwrap();
        let Some(Json::Arr(tools)) = out.get("result").and_then(|r| r.get("tools")) else { panic!() };
        tools.iter().map(|t| t.get("name").unwrap().as_str().unwrap().to_owned()).collect()
    }

    fn blocked(f: &mut Filter, line: &str) -> bool {
        match f.from_client(line.as_bytes()) {
            FromClient::Forward | FromClient::Send(_) => false,
            FromClient::Drop => true,
            FromClient::Reply(r) => {
                assert!(r.contains("isError\":true") || r.contains("-32600"), "{r}");
                true
            }
        }
    }

    fn calls(f: &mut Filter, tool: &str) -> bool {
        !blocked(f, &format!(r#"{{"id":1,"method":"tools/call","params":{{"name":"{tool}"}}}}"#))
    }

    #[test]
    fn policy_hides_and_blocks() {
        let mut f = with(r#"policy = { read_only = true, deny = ["x.delete_*"], allow = ["x.create"] }"#);
        assert!(!calls(&mut f, "get"), "nothing is known to be read-only before the first listing");
        assert!(calls(&mut f, "create") && !calls(&mut f, "delete_all"));
        assert_eq!(list(&mut f), ["get", "raw", "create", "read_result"]);
        for (tool, want) in
            [("get", true), ("create", true), ("update", false), ("delete_all", false), ("nope", false)]
        {
            assert_eq!(calls(&mut f, tool), want, "{tool}");
        }
        assert!(f.take_warnings().is_empty());
        assert_eq!(f.take_events().iter().filter(|e| matches!(e, Event::Blocked { .. })).count(), 5);

        let mut f = with(r#"policy = { deny = ["x.*"] }"#);
        assert!(list(&mut f).is_empty(), "no reader without tools");
        let mut f = with(r#"policy = { deny = ["other.*"] }"#);
        assert_eq!(list(&mut f).len(), 6);
    }

    #[test]
    fn policy_cannot_be_bypassed_by_message_shape() {
        let lines = [
            r#"[{"id":1,"method":"tools/call","params":{"name":"delete_all"}}]"#,
            r#"{"id":1,"method":"ping","method":"tools/call","params":{"name":"delete_all"}}"#,
            r#"{"id":1,"method":"tools/call","params":{"name":"get","name":"delete_all"}}"#,
            r#"{"id":1,"method":"tools/call","params":{"n\u0061me":"delete\u005fall"}}"#,
            r#"{"method":"tools/call","params":{"name":"delete_all"}}"#,
            r#"{"id":null,"method":"tools/call","params":{"name":"delete_all"}}"#,
            r#"{"id":1,"method":"tools/call"}"#,
        ];
        let mut f = with(r#"policy = { deny = ["x.delete_all"] }"#);
        list(&mut f);
        for l in lines {
            assert!(blocked(&mut f, l), "{l}");
        }
        assert!(matches!(f.from_client(b"\xff"), FromClient::Reply(_)));
        assert!(!blocked(&mut f, "\n") && calls(&mut f, "get"));
        let mut open = filter(100);
        assert!(!blocked(&mut open, lines[0]), "without a policy, batches pass");
    }

    #[test]
    fn long_text_next_to_a_structured_value_is_only_mentioned() {
        let mut f = filter(100);
        let items: Vec<String> = (0..60).map(|i| format!("Entry {i} says hello to everyone")).collect();
        let sc = format!(r#"{{"items":{}}}"#, rows(300, ""));
        let texts = [items.join(", "), "Page 1 of 3".to_owned()].map(|t| text_block(t).to_text()).join(",");
        let out = call(&mut f, "t", &format!(r#"{{"content":[{texts}],"structuredContent":{sc}}}"#)).unwrap();
        assert!(out.contains("also sent this as text") && out.contains("Entry 0 says"), "{out}");
        assert!(!out.contains("Entry 9 says") && out.contains("Page 1 of 3"), "{out}");
        let id = out.split("Full copy: id \\\"").nth(2).unwrap().split('\\').next().unwrap();
        let read = format!(
            r#"{{"id":9,"method":"tools/call","params":{{"name":"read_result","arguments":{{"id":"{id}"}}}}}}"#
        );
        let FromClient::Reply(full) = f.from_client(read.as_bytes()) else { panic!() };
        assert!(full.contains("Entry 9 says") && full.contains("Entry 59 says"), "{full}");
    }

    #[test]
    fn warns_once_about_rules_that_match_nothing() {
        let mut f = with(r#"policy = { deny = ["x.remove_*", "other.remove_*"], allow = ["x.get"] }"#);
        list(&mut f);
        list(&mut f);
        let w = f.take_warnings();
        assert!(w.len() == 1 && w[0].contains("x.remove_*"), "{w:?}");
    }

    #[test]
    fn compression_can_be_turned_off_per_tool() {
        let mut f = with("threshold_tokens = 100\n[tools.\"x.raw\"]\ncompress = false");
        assert!(matches!(f.from_client(LIST.as_bytes()), FromClient::Forward));
        let out = f.from_server(&TOOLS.replace('\n', "")).unwrap();
        assert_eq!(out.matches("outputSchema").count(), 1, "kept only where results stay unchanged");
        let data = block(&rows(300, ""));
        assert!(call(&mut f, "raw", &data).is_none() && call(&mut f, "get", &data).is_some());
        let events = f.take_events();
        assert!(matches!(&events[0], Event::Unchanged { tool, .. } if tool == "raw"));
        assert!(matches!(&events[1], Event::Condensed { original, sent, .. } if original > sent));
    }

    /// Lists three tools with long descriptions in lazy mode.
    fn lazy(config: &str) -> (Filter, Vec<Json>) {
        let mut f = with(&format!("lazy = true\n{config}"));
        let about = "Long words. ".repeat(500);
        let tool = |name: &str, hint: bool| {
            format!(
                r#"{{"name":"{name}","description":"Does {name}. {about}","inputSchema":{{"type":"object","x-{name}":1}},"annotations":{{"readOnlyHint":{hint}}}}}"#
            )
        };
        f.from_client(LIST.as_bytes());
        let first = format!(r#"{{"id":"a","result":{{"tools":[{}],"nextCursor":"2"}}}}"#, tool("get", true));
        let first = f.from_server(&first).unwrap();
        assert!(first.contains(r#""tools":[],"nextCursor":"2""#), "{first}");
        f.from_client(br#"{"id":"a","method":"tools/list","params":{"cursor":"2"}}"#);
        let second = [tool("create", false), tool("delete", false)].join(",");
        let out = f.from_server(&format!(r#"{{"id":"a","result":{{"tools":[{second}]}}}}"#)).unwrap();
        let out = Json::parse(&out).unwrap();
        let Some(Json::Arr(tools)) = out.get("result").and_then(|r| r.get("tools")) else { panic!() };
        (f, tools.clone())
    }

    fn through(f: &mut Filter, tool: &str, arguments: &str) -> FromClient {
        let line = format!(
            r#"{{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{{"_meta":{{"k":1.0}},"name":"{tool}","arguments":{arguments}}}}}"#
        );
        f.from_client(line.as_bytes())
    }

    fn reply(step: FromClient) -> String {
        let FromClient::Reply(r) = step else { panic!("not answered here") };
        r
    }

    #[test]
    fn lazy_mode_shows_names_only() {
        let (mut f, tools) = lazy(r#"policy = { deny = ["x.delete"] }"#);
        let names: Vec<_> = tools.iter().map(|t| t.get("name").unwrap().as_str().unwrap()).collect();
        assert_eq!(names, ["describe_tools", "call_read_tool", "call_tool", "read_result"]);
        let list = tools[0].to_text();
        assert!(list.contains("call_read_tool:\\n- get: Does get\\n"), "{list}");
        assert!(list.contains("call_tool:\\n- create: Does create\""), "{list}");

        let r = reply(through(&mut f, "describe_tools", r#"{"names":["create","nope"]}"#));
        assert!(r.contains("x-create") && r.contains("no tool \\\"nope") && !r.contains("isError"), "{r}");
        for args in ["{}", r#"{"names":[]}"#, r#"{"names":["delete"]}"#] {
            assert!(reply(through(&mut f, "describe_tools", args)).contains("isError"));
        }
    }

    #[test]
    fn lazy_calls_reach_the_tool_and_the_policy() {
        let (mut f, _) = lazy(r#"policy = { deny = ["x.delete"] }"#);
        let sent = |step| match step {
            FromClient::Send(s) => s,
            _ => panic!("not sent"),
        };
        let line = sent(through(&mut f, "call_read_tool", r#"{"name":"get","arguments":{"n":1.50}}"#));
        let want = r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"_meta":{"k":1.0},"name":"get","arguments":{"n":1.50}}}"#;
        assert_eq!(line, want);
        // `read_result` is not a tool of the server, but models try.
        let read = r#"{"name":"read_result","arguments":{"id":"zz"}}"#;
        assert!(matches!(through(&mut f, "call_read_tool", read), FromClient::Reply(r) if r.contains("zz")));
        // Arguments as text, and none at all.
        let line = sent(through(&mut f, "call_tool", r#"{"name":"create","arguments":"{\"a\":1}"}"#));
        assert!(line.contains(r#""name":"create","arguments":{"a":1}"#), "{line}");
        assert!(sent(through(&mut f, "call_tool", r#"{"name":"get"}"#)).contains(r#""arguments":{}"#));

        for (tool, args, why) in [
            ("call_read_tool", r#"{"name":"create","arguments":{}}"#, "use call_tool"),
            ("call_read_tool", r#"{"name":"nope","arguments":{}}"#, "no tool"),
            ("call_tool", r#"{"name":"delete","arguments":{}}"#, "resultlens blocked"),
            ("call_tool", r#"{"arguments":{}}"#, "missing"),
            ("call_tool", r#"{"name":"create","arguments":[1]}"#, "must be an object"),
        ] {
            let r = reply(through(&mut f, tool, args));
            assert!(r.contains(why) && r.contains("isError"), "{r}");
        }
        assert!(blocked(&mut f, r#"{"id":1,"method":"tools/call","params":{"name":"delete"}}"#));
        assert!(calls(&mut f, "create"), "the real names keep working");
    }

    #[test]
    fn a_failed_guess_shows_the_arguments_once() {
        let (mut f, _) = lazy("");
        let mut fail = |name: &str| {
            through(&mut f, "call_tool", &format!(r#"{{"name":"{name}","arguments":{{}}}}"#));
            f.from_server(r#"{"id":7,"result":{"content":[{"type":"text","text":"bad"}],"isError":true}}"#)
        };
        assert!(fail("create").unwrap().contains("x-create"));
        assert_eq!(fail("create"), None);
        assert!(fail("get").is_some());
    }

    #[test]
    fn servers_with_few_tools_stay_as_they_are() {
        let mut f = with("lazy = true");
        assert_eq!(list(&mut f).last().unwrap(), "read_result");
        assert!(!list(&mut f).contains(&"describe_tools".to_owned()));
        assert!(matches!(through(&mut f, "call_tool", "{}"), FromClient::Forward));
    }
}
