//! Decides, message by message, what passes through untouched and what is rewritten.
//!
//! Client and server negotiate with each other directly; only three things are changed:
//! `tools/list` results gain `read_result`, calls to `read_result` are answered here, and
//! oversized `tools/call` results are condensed. Everything else keeps its exact bytes.

use std::collections::HashMap;

use serde::Deserialize;
use serde_json::value::RawValue;

use crate::digest::{self, Hint, digest};
use crate::json::Json;
use crate::read_result::{self, Args};
use crate::store::Store;
use crate::tokens;

const READER: &str = "read_result";
/// Used instead if the server already has a tool called `read_result`.
const READER_ALT: &str = "resultlens_read_result";

pub const DEFAULT_THRESHOLD: usize = 4000;
/// Documents are often needed whole, so they are left alone up to this many times the threshold.
const TEXT_FACTOR: f64 = 2.5;
/// A digest larger than this share of the original is not worth an extra call.
const MAX_RATIO: f64 = 0.6;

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
    /// Send this line back to the client; the server never sees the request.
    Reply(String),
}

pub struct Filter {
    threshold: usize,
    store: Store,
    pending: HashMap<String, Pending>,
    reader: &'static str,
    listed: usize,
}

impl Filter {
    pub fn new(name: &str, threshold: usize) -> Filter {
        Filter { threshold, store: Store::new(name), pending: HashMap::new(), reader: READER, listed: 0 }
    }

    pub fn from_client(&mut self, line: &str) -> FromClient {
        // Batches and malformed lines are none of our business: the server answers them.
        let Ok(msg) = serde_json::from_str::<Envelope>(line) else { return FromClient::Forward };
        let params = || msg.params.and_then(|p| Json::parse(p.get()));
        match (msg.method.as_deref(), msg.id) {
            (Some("tools/list"), Some(id)) => {
                let first_page = params().is_none_or(|p| p.get("cursor").is_none_or(Json::is_blank));
                self.pending.insert(id.get().to_owned(), Pending::List { first_page });
            }
            (Some("tools/call"), Some(id)) => {
                let params = params().unwrap_or(Json::Null);
                let tool = params.get("name").and_then(Json::as_str).unwrap_or_default();
                if tool == self.reader {
                    return FromClient::Reply(self.read(id.get(), &params));
                }
                self.pending.insert(id.get().to_owned(), Pending::Call { tool: tool.to_owned() });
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
            Pending::Call { tool } => self.edit_call(&mut result, &tool)?,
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
        self.listed += tools.len();
        for t in tools.iter_mut() {
            if t.get("name").and_then(Json::as_str) == Some(READER) {
                self.reader = READER_ALT;
            }
            // Servers must return data that fits `outputSchema`, and a digest does not.
            t.remove("outputSchema");
        }
        if last_page && self.listed > 0 {
            tools.push(read_result::definition(self.reader));
        }
        Some(())
    }

    fn edit_call(&mut self, result: &mut Json, tool: &str) -> Option<()> {
        let complete = result.get("resultType").is_none_or(|t| t.as_str() == Some("complete"));
        if !complete || result.get("isError") == Some(&Json::Bool(true)) {
            return None;
        }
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
                self.condense_block(b, tool);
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

    /// Shorter text for `text`, or `None` if it should stay as it is.
    fn condense(&mut self, text: &str, tool: &str) -> Option<String> {
        if !tokens::exceeds(text, self.threshold) || !self.store.should_condense(tool) {
            return None;
        }
        let parsed = Json::parse(text).filter(|v| !v.is_scalar());
        let compact = parsed.as_ref().map(Json::to_text);
        let is_text = parsed.as_ref().is_none_or(|v| digest::dominant_text(v).is_some());
        let limit = if is_text { (self.threshold as f64 * TEXT_FACTOR) as usize } else { self.threshold };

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
            self.store.record_read(&args.id, tokens::count(&text));
            Ok(text)
        });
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
        response(request_id, &Json::Obj(result))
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

    fn call(f: &mut Filter, tool: &str, result: &str) -> Option<String> {
        let req =
            format!(r#"{{"id":7,"method":"tools/call","params":{{"name":"{tool}","arguments":{{}}}}}}"#);
        assert!(matches!(f.from_client(&req), FromClient::Forward));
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
        let mut f = Filter::new("x", 100);
        assert!(matches!(f.from_client(LIST), FromClient::Forward));
        let out = f.from_server(r#"{"id":"a","result":{"tools":[{"name":"read_result"}]}}"#).unwrap();
        assert!(out.contains(r#""name":"resultlens_read_result""#), "{out}");
        assert!(call(&mut f, "read_result", &block("hi")).is_none(), "the server's own tool still works");
        let out = call(&mut f, "t", &block(&rows(300, ""))).unwrap();
        assert!(out.contains("next: resultlens_read_result("), "{out}");
    }

    #[test]
    fn leaves_servers_without_tools_alone() {
        let mut f = Filter::new("x", 100);
        assert!(matches!(f.from_client(LIST), FromClient::Forward));
        assert_eq!(
            f.from_server(r#"{"id":"a","result":{"tools":[]}}"#).unwrap(),
            r#"{"jsonrpc":"2.0","id":"a","result":{"tools":[]}}"#
        );
        assert!(matches!(f.from_client(LIST), FromClient::Forward));
        assert!(f.from_server(r#"{"id":"a","error":{"code":-32601,"message":"no"}}"#).is_none());
    }

    #[test]
    fn dropping_indentation_can_be_enough() {
        let mut f = Filter::new("x", 1000);
        let pretty = rows(40, "\n                    \t \t \t ");
        assert!(tokens::count(&pretty) > 1000 && tokens::count(&rows(40, "")) < 1000);
        let out = call(&mut f, "t", &block(&pretty)).unwrap();
        assert_eq!(out, format!(r#"{{"jsonrpc":"2.0","id":7,"result":{}}}"#, block(&rows(40, ""))));
    }

    #[test]
    fn plain_text_gets_a_higher_limit() {
        let mut f = Filter::new("x", 1000);
        let text = |n: usize| (0..n).map(|i| format!("line number {i}\n")).collect::<String>();
        assert!(call(&mut f, "t", &block(&text(400))).is_none());
        assert!(call(&mut f, "t", &block(&text(4000))).unwrap().contains("text, 4000 lines"));
    }

    #[test]
    fn stops_condensing_a_tool_that_is_always_read_in_full() {
        let mut f = Filter::new("x", 1000);
        let data = block(&rows(300, ""));
        for _ in 0..2 {
            let out = call(&mut f, "t", &data).unwrap();
            let id = out.split("id \\\"").nth(1).unwrap().split('\\').next().unwrap().to_owned();
            for offset in (0..300).step_by(50) {
                let req = format!(
                    r#"{{"id":8,"method":"tools/call","params":{{"name":"read_result","arguments":{{"id":"{id}","offset":{offset}}}}}}}"#
                );
                assert!(matches!(f.from_client(&req), FromClient::Reply(r) if !r.contains("isError")));
            }
        }
        assert!(call(&mut f, "t", &data).is_none());
        assert!(call(&mut f, "other", &data).is_some());
    }

    #[test]
    fn ignores_noise_and_forgets_cancelled_calls() {
        let mut f = Filter::new("x", 100);
        for line in ["", "not json", "[]", r#"[{"id":1,"method":"tools/call"}]"#, r#"{"id":1}"#] {
            assert!(matches!(f.from_client(line), FromClient::Forward));
            assert!(f.from_server(line).is_none());
        }
        let _ = f.from_client(r#"{"id":7,"method":"tools/call","params":{"name":"t"}}"#);
        let _ = f.from_client(r#"{"method":"notifications/cancelled","params":{"requestId":7}}"#);
        assert!(f.pending.is_empty());
    }
}
