//! Reaches a remote MCP server over Streamable HTTP and presents it as a stdio server.
//!
//! Messages are relayed as they are, like in `wrap`; only the transport's own headers,
//! sessions and event streams are handled here. The protocol has two generations: up to
//! 2025-11-25 there are sessions, a stream for messages that answer no request, and streams
//! that can be resumed. Since 2026-07-28 there is none of this, and every request repeats some
//! of its content in headers. Requests of the second kind name their version in `_meta`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use anyhow::{Context, Result};
use reqwest::header::{ACCEPT, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue, LOCATION, WWW_AUTHENTICATE};
use reqwest::{Client, RequestBuilder, Response, StatusCode, Url, redirect};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::task::AbortHandle;

use super::filter::Filter;
use super::param_headers::{ParamHeader, encode, wanted};
use super::relay::{GRACE, Relay, stop_signal};
use super::sse::Sse;
use crate::json::Json;
use crate::stats::Recorder;

const SESSION: HeaderName = HeaderName::from_static("mcp-session-id");
const VERSION: HeaderName = HeaderName::from_static("mcp-protocol-version");
const METHOD: HeaderName = HeaderName::from_static("mcp-method");
const NAME: HeaderName = HeaderName::from_static("mcp-name");
const LAST_EVENT: HeaderName = HeaderName::from_static("last-event-id");
const EVENTS: &str = "text/event-stream";

const CONNECT: Duration = Duration::from_secs(15);
/// How long a notification may hold up the messages after it.
const NOTIFY: Duration = Duration::from_secs(10);
/// How long to wait for the end of a stream after its answer, to use the connection again.
const REUSE: Duration = Duration::from_secs(1);
const GOODBYE: Duration = Duration::from_secs(2);
/// Attempts in a row to resume a stream without any progress.
const RESUMES: u32 = 5;
const MAX_RETRY: Duration = Duration::from_secs(60);
/// A larger message is more likely a mistake or an attack than an answer.
const MAX_MESSAGE: usize = 256 << 20;
const MAX_ERROR: usize = 64 << 10;
/// Error code of the protocol for headers that do not match the body.
const HEADER_MISMATCH: &str = "-32020";

const NO_BATCH: &[u8] = br#"{"jsonrpc":"2.0","id":null,"error":{"code":-32600,"message":"resultlens does not support batches for remote servers"}}"#;

/// Returns the exit code to use.
pub async fn run(url: Url, headers: HeaderMap, filter: Filter, stats: Option<Recorder>) -> Result<i32> {
    let client = client(headers)?;
    let (relay, writer) = Relay::start(filter, stats);
    let link = Arc::new(Link {
        client,
        url,
        relay: relay.clone(),
        state: Mutex::default(),
        renewing: tokio::sync::Mutex::default(),
        running: Mutex::default(),
    });
    let ended = tokio::select! {
        () = link.clone().pump(BufReader::new(tokio::io::stdin())) => true,
        () = stop_signal() => false,
    };
    if ended {
        // Answers may still be on their way.
        let _ = tokio::time::timeout(GRACE, link.idle()).await;
    }
    link.close().await;
    drop(link);
    relay.finish(writer).await;
    Ok(0)
}

fn client(headers: HeaderMap) -> Result<Client> {
    // Credentials must not follow a redirect to another place, and only these two kinds of
    // redirect keep the body of a request.
    let redirects = redirect::Policy::custom(|to| {
        let keeps_body = matches!(to.status().as_u16(), 307 | 308);
        let same_origin = to.previous().iter().all(|from| from.origin() == to.url().origin());
        if keeps_body && same_origin && to.previous().len() < 5 { to.follow() } else { to.stop() }
    });
    Client::builder()
        .default_headers(headers)
        .user_agent(concat!("resultlens/", env!("CARGO_PKG_VERSION")))
        .redirect(redirects)
        .connect_timeout(CONNECT)
        .tcp_keepalive(Duration::from_secs(30))
        .build()
        .context("cannot set up HTTP")
}

/// What a server says to someone who only introduces themselves.
pub enum Probe {
    Works,
    /// Without other credentials.
    Refused,
    Fails(String),
}

pub async fn probe(url: &str, headers: &[(String, String)]) -> Probe {
    let map: Option<HeaderMap> = headers
        .iter()
        .map(|(k, v)| Some((HeaderName::try_from(k).ok()?, HeaderValue::try_from(v.trim()).ok()?)))
        .collect();
    let (Some(map), Ok(url)) = (map, Url::parse(url)) else {
        return Probe::Fails("its URL or headers are not valid".into());
    };
    let Ok(client) = client(map) else { return Probe::Fails("HTTP does not work here".into()) };
    let hello = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"resultlens","version":"0"}}}"#;
    let request = client
        .post(url.clone())
        .header(CONTENT_TYPE, "application/json")
        .header(ACCEPT, "application/json, text/event-stream")
        .timeout(CONNECT)
        .body(hello);
    let resp = match request.send().await {
        Ok(resp) => resp,
        Err(e) => return Probe::Fails(format!("the server cannot be reached: {}", causes(e))),
    };
    if resp.status().is_success() {
        let kind = media_type(&resp);
        if kind != "application/json" && kind != EVENTS {
            return Probe::Fails(format!("the server answers with {kind:?}, which is not MCP over HTTP"));
        }
        if let Some(session) = session_of(&resp) {
            let _ = client.delete(url).header(SESSION, session).timeout(GOODBYE).send().await;
        }
        return Probe::Works;
    }
    if matches!(resp.status().as_u16(), 401 | 403) || resp.headers().contains_key(WWW_AUTHENTICATE) {
        return Probe::Refused;
    }
    let refusal = Refusal::read(resp).await;
    // A server for newer protocols only still answers in the language of MCP.
    if refusal.json.is_some() { Probe::Works } else { Probe::Fails(refusal.text) }
}

struct Link {
    client: Client,
    url: Url,
    relay: Arc<Relay>,
    state: Mutex<State>,
    /// Held while a new session is being made, so that only one is.
    renewing: tokio::sync::Mutex<()>,
    /// Requests without an answer yet, by id.
    running: Mutex<HashMap<String, Running>>,
}

#[derive(Default)]
struct State {
    session: Option<String>,
    /// Negotiated by `initialize`.
    version: Option<String>,
    /// The client's `initialize` request, to repeat when the server forgets the session.
    hello: Option<Arc<Message>>,
    /// Headers that tools want, by tool.
    params: HashMap<String, Vec<ParamHeader>>,
    listener: Option<AbortHandle>,
}

struct Running {
    task: AbortHandle,
    modern: bool,
    /// Stays open on purpose, so there is no point in waiting for it.
    lasting: bool,
}

/// A line from the client.
struct Message {
    body: Vec<u8>,
    /// As written, including quotes.
    id: Option<String>,
    method: String,
    params: Json,
    /// Only since protocol 2026-07-28.
    version: Option<String>,
}

impl Message {
    fn new(body: Vec<u8>) -> Message {
        let json = std::str::from_utf8(&body).ok().and_then(Json::parse).unwrap_or(Json::Null);
        let method = json.get("method").and_then(Json::as_str).unwrap_or_default().to_owned();
        let params = json.get("params").cloned().unwrap_or(Json::Null);
        let version = params.get("_meta").and_then(|m| m.get("io.modelcontextprotocol/protocolVersion"));
        let version = version.and_then(Json::as_str).map(str::to_owned);
        Message { id: json.get("id").map(Json::to_text), method, params, version, body }
    }

    fn is_request(&self) -> bool {
        self.id.is_some() && !self.method.is_empty()
    }

    fn param(&self, name: &str) -> Option<&str> {
        self.params.get(name).and_then(Json::as_str)
    }
}

/// Why a request got no answer.
enum Failure {
    /// Told to the client.
    Because(String),
    /// Nobody is left to tell.
    ClientGone,
}

impl From<String> for Failure {
    fn from(why: String) -> Failure {
        Failure::Because(why)
    }
}

impl Link {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().expect("never poisoned")
    }

    fn running(&self) -> MutexGuard<'_, HashMap<String, Running>> {
        self.running.lock().expect("never poisoned")
    }

    /// Sends the client's messages until there are no more.
    async fn pump(self: Arc<Self>, mut input: impl AsyncBufReadExt + Unpin) {
        while let Some(line) = self.relay.next_line(&mut input).await {
            if line.trim_ascii().is_empty() {
                continue;
            }
            if line.trim_ascii_start().starts_with(b"[") {
                // Only protocol 2025-03-26 had them. Without a reply, the client would wait forever.
                if self.relay.deliver(NO_BATCH.to_vec()).await.is_none() {
                    return;
                }
                continue;
            }
            let msg = Arc::new(Message::new(line));
            if msg.is_request() {
                self.clone().start(msg);
            } else {
                // Later messages can depend on this one, so keep their order.
                self.clone().notify(&msg).await;
            }
        }
    }

    fn start(self: Arc<Self>, msg: Arc<Message>) {
        let id = msg.id.clone().expect("requests have an id");
        if msg.method == "initialize" {
            self.state().hello = Some(msg.clone());
        }
        let modern = msg.version.is_some();
        let lasting = msg.method == "subscriptions/listen";
        let link = self.clone();
        let mut running = self.running(); // held until the task is listed
        let task = tokio::spawn(async move {
            if let Err(Failure::Because(why)) = link.request(&msg).await {
                let id = msg.id.as_deref().unwrap_or("null");
                eprintln!("resultlens: {why}");
                let mut line = format!(r#"{{"jsonrpc":"2.0","id":{id},"error":{{"code":-32000,"message":"#);
                crate::json::write_str(&format!("resultlens: {why}"), &mut line);
                line.push_str("}}");
                let _ = link.relay.deliver(line.into_bytes()).await;
                link.running().remove(id);
            }
        });
        running.insert(id, Running { task: task.abort_handle(), modern, lasting });
    }

    /// Sends something that has no answer.
    async fn notify(self: Arc<Self>, msg: &Message) {
        let cancelled = (msg.method == "notifications/cancelled")
            .then(|| msg.params.get("requestId").map(Json::to_text))
            .flatten()
            .and_then(|id| self.running().remove(&id));
        if cancelled.as_ref().is_none_or(|r| !r.modern) {
            let sent = tokio::time::timeout(NOTIFY, async {
                let resp = self.post(msg).await?;
                if resp.status().is_success() { Ok(()) } else { Err(describe(resp).await) }
            });
            match sent.await {
                Ok(Ok(())) => {}
                Ok(Err(why)) => eprintln!("resultlens: a notification was not accepted: {why}"),
                Err(_) => eprintln!("resultlens: a notification got no reply"),
            }
        }
        if let Some(r) = cancelled {
            r.task.abort(); // since 2026-07-28, closing the connection is how to cancel
        }
        if msg.method == "notifications/initialized" {
            self.listen();
        }
    }

    async fn post(&self, msg: &Message) -> Result<Response, String> {
        let mut req = self.client.post(self.url.clone());
        req = req
            .header(CONTENT_TYPE, "application/json")
            .header(ACCEPT, "application/json, text/event-stream");
        if let Some(version) = &msg.version {
            req = req.header(VERSION, encode(version)).header(METHOD, encode(&msg.method));
            let name = match msg.method.as_str() {
                "tools/call" | "prompts/get" => msg.param("name"),
                "resources/read" => msg.param("uri"),
                _ => None,
            };
            if let Some(name) = name {
                req = req.header(NAME, encode(name));
                if msg.method == "tools/call" {
                    let arguments = msg.params.get("arguments").unwrap_or(&Json::Null);
                    for h in self.state().params.get(name).into_iter().flatten() {
                        if let Some(value) = h.value(arguments) {
                            req = req.header(h.name.clone(), value);
                        }
                    }
                }
            }
        } else if msg.method != "initialize" {
            req = self.with_session(req);
        }
        req.body(msg.body.clone()).send().await.map_err(|e| self.unreachable(e))
    }

    fn with_session(&self, mut req: RequestBuilder) -> RequestBuilder {
        let state = self.state();
        for (name, value) in [(SESSION, &state.session), (VERSION, &state.version)] {
            if let Some(value) = value.as_ref().and_then(|v| HeaderValue::try_from(v).ok()) {
                req = req.header(name, value);
            }
        }
        req
    }

    /// Leaves out the path and query of the URL, which can contain a key.
    fn unreachable(&self, e: reqwest::Error) -> String {
        let place = self.url.origin().ascii_serialization();
        format!("cannot reach {place}: {}", causes(e))
    }

    /// Sends a request and passes on everything up to its answer.
    async fn request(self: &Arc<Self>, msg: &Message) -> Result<(), Failure> {
        let mut retried = false;
        loop {
            let session = if msg.version.is_none() { self.state().session.clone() } else { None };
            let resp = self.post(msg).await?;
            let status = resp.status();
            if status.is_success() {
                if msg.method == "initialize" {
                    self.state().session = session_of(&resp);
                }
                return match media_type(&resp).as_str() {
                    "application/json" => {
                        let body = read_all(resp, MAX_MESSAGE).await?;
                        if body.trim_ascii().is_empty() {
                            return Err(Failure::Because("the server sent an empty answer".into()));
                        }
                        self.answer(msg, body).await
                    }
                    EVENTS => self.follow(msg, resp).await,
                    other => Err(Failure::Because(format!(
                        "the server answered with {other:?}, which is not MCP over HTTP; check the URL"
                    ))),
                };
            }

            let first = !std::mem::replace(&mut retried, true);
            let error = Refusal::read(resp).await;
            if let Some(old) = session.filter(|_| first && msg.method != "initialize" && error.lost_session())
            {
                self.renew(&old).await?;
                continue;
            }
            if first && msg.method == "tools/call" && error.code() == Some(HEADER_MISMATCH) {
                // The client may know the tool from an earlier run, but we have not seen it yet.
                self.learn_headers(msg).await?;
                continue;
            }
            return match error.json {
                Some(Json::Obj(mut members)) => {
                    // Errors about the request as a whole can lack its id.
                    members.retain(|(k, _)| k != "id");
                    let id = msg.id.as_deref().and_then(Json::parse).unwrap_or(Json::Null);
                    members.insert(1.min(members.len()), ("id".into(), id));
                    self.answer(msg, Json::Obj(members).to_text().into_bytes()).await
                }
                _ => Err(Failure::Because(error.text)),
            };
        }
    }

    /// Reads a stream until the answer, resuming it where it breaks off if possible.
    async fn follow(self: &Arc<Self>, msg: &Message, mut resp: Response) -> Result<(), Failure> {
        let mut sse = Sse::default();
        let mut failures = 0;
        loop {
            let before = sse.last_id.clone();
            while let Some(data) = next_event(&mut resp, &mut sse).await? {
                if is_answer(&data) {
                    self.answer(msg, data).await?;
                    // At most a few bytes are left.
                    let rest = async { while let Ok(Some(_)) = resp.chunk().await {} };
                    let _ = tokio::time::timeout(REUSE, rest).await;
                    return Ok(());
                }
                self.relay.deliver(one_line(data)).await.ok_or(Failure::ClientGone)?;
            }
            if sse.last_id != before {
                failures = 0;
            }
            // A new connection continues the stream, if the server marked a place for that.
            let id = sse.last_id.clone().filter(|_| msg.version.is_none());
            let Some(id) = id else {
                return Err(Failure::Because("the server closed the connection before it answered".into()));
            };
            loop {
                if failures == RESUMES {
                    let why = "the connection broke before the answer, and the server did not resume it";
                    return Err(Failure::Because(why.into()));
                }
                tokio::time::sleep(pause(sse.retry, failures)).await;
                failures += 1;
                if let Ok(r) = self.get(Some(&id)).await
                    && r.status().is_success()
                    && media_type(&r) == EVENTS
                {
                    resp = r;
                    break;
                }
            }
            sse.restart();
        }
    }

    /// Passes on the answer to a request.
    async fn answer(&self, msg: &Message, data: Vec<u8>) -> Result<(), Failure> {
        let mut line = one_line(data);
        let json = matches!(msg.method.as_str(), "initialize" | "tools/list")
            .then(|| std::str::from_utf8(&line).ok().and_then(Json::parse))
            .flatten();
        if let Some(mut json) = json {
            if msg.method == "initialize" {
                self.negotiated(&json);
            } else if msg.version.is_some() && self.learn(&mut json) {
                line = json.to_text().into_bytes();
            }
        }
        // From here on, cancelling is too late, and shutting down has to wait only for delivery.
        let sent = self.relay.deliver(line).await;
        self.running().remove(msg.id.as_deref().unwrap_or_default());
        sent.ok_or(Failure::ClientGone)
    }

    fn negotiated(&self, answer: &Json) {
        let version = answer.get("result").and_then(|r| r.get("protocolVersion")).and_then(Json::as_str);
        self.state().version = version.map(str::to_owned);
    }

    /// Notes which headers the listed tools want. Returns whether tools had to be removed.
    fn learn(&self, answer: &mut Json) -> bool {
        let tools = answer.get_mut("result").and_then(|r| r.get_mut("tools"));
        let Some(Json::Arr(tools)) = tools else { return false };
        let before = tools.len();
        tools.retain(|tool| {
            let name = tool.get("name").and_then(Json::as_str).unwrap_or_default();
            match wanted(tool.get("inputSchema").unwrap_or(&Json::Null)) {
                Ok(headers) => {
                    self.state().params.insert(name.to_owned(), headers);
                    true
                }
                Err(why) => {
                    eprintln!("resultlens: warning: tool {name:?} is left out: {why}");
                    false
                }
            }
        });
        tools.len() != before
    }

    /// Lists all tools for ourselves.
    async fn learn_headers(&self, msg: &Message) -> Result<(), String> {
        let mut cursor = None;
        for _ in 0..100 {
            let meta = msg.params.get("_meta").cloned().unwrap_or(Json::Null);
            let mut params = vec![("_meta".to_owned(), meta)];
            params.extend(cursor.map(|c| ("cursor".to_owned(), c)));
            let request = Json::Obj(vec![
                ("jsonrpc".into(), Json::str("2.0")),
                ("id".into(), Json::str("resultlens")),
                ("method".into(), Json::str("tools/list")),
                ("params".into(), Json::Obj(params)),
            ]);
            let mut answer = self.ask(&Message::new(request.to_text().into_bytes())).await?.0;
            self.learn(&mut answer);
            cursor =
                answer.get("result").and_then(|r| r.get("nextCursor")).filter(|c| !c.is_blank()).cloned();
            if cursor.is_none() {
                break;
            }
        }
        Ok(())
    }

    /// Starts a new session after the server dropped the old one, as the client did at first.
    async fn renew(self: &Arc<Self>, old: &str) -> Result<(), String> {
        let _guard = self.renewing.lock().await;
        let hello = {
            let state = self.state();
            if state.session.as_deref() != Some(old) {
                return Ok(()); // another request was faster
            }
            state.hello.clone().ok_or("the session ended")?
        };
        let (answer, session) = self.ask(&hello).await.map_err(|e| format!("the session ended, and {e}"))?;
        if answer.get("result").is_none() {
            return Err("the session ended, and the server refused a new one".into());
        }
        self.negotiated(&answer);
        self.state().session = session;
        let ready = br#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#;
        self.post(&Message::new(ready.to_vec())).await?;
        self.listen();
        Ok(())
    }

    /// Sends a request of our own and returns its answer and the session it came with.
    async fn ask(&self, msg: &Message) -> Result<(Json, Option<String>), String> {
        let mut resp = self.post(msg).await?;
        if !resp.status().is_success() {
            return Err(describe(resp).await);
        }
        let session = session_of(&resp);
        let data = if media_type(&resp) == EVENTS {
            let mut sse = Sse::default();
            loop {
                match next_event(&mut resp, &mut sse).await? {
                    Some(data) if is_answer(&data) => break data,
                    Some(_) => {}
                    None => return Err("the server closed the connection before it answered".into()),
                }
            }
        } else {
            read_all(resp, MAX_MESSAGE).await?
        };
        let json = std::str::from_utf8(&data).ok().and_then(Json::parse);
        Ok((json.ok_or("the server sent an answer that is not JSON")?, session))
    }

    /// Opens the stream for messages that belong to no request. Servers need not have one.
    fn listen(self: &Arc<Self>) {
        let link = self.clone();
        let task = tokio::spawn(async move {
            let mut sse = Sse::default();
            let mut failures = 0;
            loop {
                let id = sse.last_id.clone();
                match link.get(id.as_deref()).await {
                    Ok(mut resp) if resp.status().is_success() && media_type(&resp) == EVENTS => {
                        sse.restart();
                        while let Ok(Some(data)) = next_event(&mut resp, &mut sse).await {
                            failures = 0;
                            if link.relay.deliver(one_line(data)).await.is_none() {
                                return;
                            }
                        }
                    }
                    Ok(resp) if !resp.status().is_server_error() => return,
                    _ => {}
                }
                tokio::time::sleep(pause(sse.retry, failures)).await;
                failures += 1;
            }
        });
        if let Some(old) = self.state().listener.replace(task.abort_handle()) {
            old.abort();
        }
    }

    async fn get(&self, last_event: Option<&str>) -> reqwest::Result<Response> {
        let mut req = self.with_session(self.client.get(self.url.clone())).header(ACCEPT, EVENTS);
        if let Some(id) = last_event.and_then(|id| HeaderValue::from_bytes(id.as_bytes()).ok()) {
            req = req.header(LAST_EVENT, id);
        }
        req.send().await
    }

    /// Waits until every request has its answer.
    async fn idle(&self) {
        while self.running().values().any(|r| !r.lasting) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    async fn close(&self) {
        self.running().drain().for_each(|(_, r)| r.task.abort());
        if let Some(listener) = self.state().listener.take() {
            listener.abort();
        }
        if self.state().session.is_some() {
            // Only a courtesy: servers also have to deal with clients that just disappear.
            let bye = self.with_session(self.client.delete(self.url.clone()));
            let _ = tokio::time::timeout(GOODBYE, bye.send()).await;
        }
    }
}

/// An HTTP error.
struct Refusal {
    status: StatusCode,
    text: String,
    /// The JSON-RPC error in it. Those of 401 and 403 are left to `text`, which has advice.
    json: Option<Json>,
}

impl Refusal {
    async fn read(resp: Response) -> Refusal {
        let status = resp.status();
        let header = |name| resp.headers().get(name).and_then(|v: &HeaderValue| v.to_str().ok());
        let mut text = format!("the server answered with HTTP {status}");
        match status.as_u16() {
            300..=399 => {
                text +=
                    &format!(" to {}; use that URL if you trust it", header(LOCATION).unwrap_or("nowhere"));
            }
            // Not only with 401: GitHub answers 400 to a token that looks wrong.
            _ if header(WWW_AUTHENTICATE).is_some_and(|h| h.contains("resource_metadata")) => {
                text += "; it wants a token (--bearer-env), or a login in the browser, which resultlens \
                         does not support yet";
            }
            401 | 403 => text += "; check the token",
            404 | 405 => {
                text += "; check the URL. The older HTTP+SSE transport is not supported";
            }
            _ => {}
        }
        let kind = media_type(&resp);
        let is_json = kind == "application/json";
        let body = read_all(resp, MAX_ERROR).await.unwrap_or_default();
        let body = String::from_utf8_lossy(&body);
        let json = Json::parse(&body).filter(|j| is_json && j.get("error").is_some());
        let message = json.as_ref().and_then(|j| j.get("error")?.get("message")?.as_str());
        let detail = message.unwrap_or(if is_json || kind == "text/plain" { body.as_ref() } else { "" });
        if !detail.trim().is_empty() {
            text += &format!(": {}", detail.trim().chars().take(300).collect::<String>());
        }
        let json = json.filter(|j| {
            let known = j.get("error").and_then(|e| e.get("code")).is_some();
            known && !matches!(status.as_u16(), 401 | 403)
        });
        Refusal { status, text, json }
    }

    fn code(&self) -> Option<&str> {
        match self.json.as_ref()?.get("error")?.get("code")? {
            Json::Num(n) => Some(n),
            _ => None,
        }
    }

    /// The protocol asks for 404, but many servers follow an example that answers 400.
    fn lost_session(&self) -> bool {
        self.status == StatusCode::NOT_FOUND
            || (self.status == StatusCode::BAD_REQUEST && self.text.to_lowercase().contains("session"))
    }
}

async fn describe(resp: Response) -> String {
    Refusal::read(resp).await.text
}

fn causes(e: reqwest::Error) -> String {
    let e = anyhow::Error::new(e.without_url());
    e.chain().skip(1).last().map_or_else(|| e.to_string(), ToString::to_string)
}

fn session_of(resp: &Response) -> Option<String> {
    resp.headers().get(SESSION).and_then(|v| v.to_str().ok()).map(str::to_owned)
}

fn media_type(resp: &Response) -> String {
    let value = resp.headers().get(CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or_default();
    value.split(';').next().unwrap_or_default().trim().to_ascii_lowercase()
}

/// The wait before attempt number `failures`, counted from 0.
fn pause(wanted: Option<Duration>, failures: u32) -> Duration {
    let base = wanted.unwrap_or(Duration::from_secs(1));
    base.saturating_mul(1 << failures.min(10)).min(MAX_RETRY.max(base))
}

async fn read_all(mut resp: Response, limit: usize) -> Result<Vec<u8>, String> {
    let mut body = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|e| format!("the answer broke off: {}", causes(e)))? {
        if body.len() + chunk.len() > limit {
            return Err("the answer is too large".into());
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// The next message of a stream, or `None` when the connection ends, for whatever reason.
async fn next_event(resp: &mut Response, sse: &mut Sse) -> Result<Option<Vec<u8>>, String> {
    loop {
        if let Some(data) = sse.next() {
            return Ok(Some(data));
        }
        match resp.chunk().await {
            Ok(Some(chunk)) => sse.push(&chunk),
            Ok(None) | Err(_) => return Ok(None),
        }
        if sse.held() > MAX_MESSAGE {
            return Err("the answer is too large".into());
        }
    }
}

/// Servers can send notifications and requests of their own before the answer.
fn is_answer(data: &[u8]) -> bool {
    #[derive(serde::Deserialize)]
    struct Head {
        method: Option<serde::de::IgnoredAny>,
        id: Option<serde::de::IgnoredAny>,
    }
    serde_json::from_slice::<Head>(data).is_ok_and(|h| h.method.is_none() && h.id.is_some())
}

/// Stdio needs a message on one line. Line breaks in JSON can only be between its parts.
fn one_line(mut data: Vec<u8>) -> Vec<u8> {
    for b in &mut data {
        if matches!(b, b'\n' | b'\r') {
            *b = b' ';
        }
    }
    data
}
