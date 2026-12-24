//! Drives the real binary in front of the HTTP side of `examples/fake_server.rs`.

mod common;

use std::io::{BufRead, BufReader};
use std::process::{Child, ChildStdout, Command, Stdio};

use common::{Session, TempDir, VERSIONS, fake, id_in, text};
use serde_json::{Value, json};

/// Stops the server at the end of the test.
struct Server {
    child: Child,
    log: BufReader<ChildStdout>,
    port: String,
}

impl Server {
    fn start(token: Option<&str>) -> Server {
        let mut cmd = Command::new(fake());
        cmd.arg("--http").stdout(Stdio::piped());
        if let Some(t) = token {
            cmd.env("FAKE_TOKEN", t);
        }
        let mut child = cmd.spawn().unwrap();
        let log = BufReader::new(child.stdout.take().unwrap());
        let mut server = Server { child, log, port: String::new() };
        server.port = server.event();
        server
    }

    fn event(&mut self) -> String {
        let mut line = String::new();
        self.log.read_line(&mut line).unwrap();
        line.trim().to_owned()
    }

    /// Reads events up to this one; the test hangs if it never comes.
    fn expect(&mut self, event: &str) {
        while self.event() != event {}
    }

    fn url(&self) -> String {
        format!("http://127.0.0.1:{}/mcp", self.port)
    }

    fn command(&self, args: &[&str]) -> Command {
        let dir = TempDir::nowhere();
        let mut cmd = dir.proxy(&["wrap", "--name", "fake", "--no-stats", "--url"]);
        cmd.arg(self.url()).args(args).env("NO_PROXY", "127.0.0.1");
        cmd
    }

    fn session(&self, version: &'static str) -> Session {
        Session::start(self.command(&[]), version)
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn error(line: &str) -> String {
    let msg: Value = serde_json::from_str(line).unwrap();
    assert!(msg["id"].is_u64(), "{line}");
    msg["error"]["message"].as_str().unwrap_or_else(|| panic!("{line}")).to_owned()
}

#[test]
fn remote_traffic_equals_a_local_server() {
    for v in VERSIONS {
        let server = Server::start(None);
        let (mut a, mut b) = (Session::direct(v), server.session(v));
        assert_eq!(a.hello, b.hello, "{v}");
        let args = json!({"n": 12_345_678_901_234_567_890_u64, "f": 1e300, "s": "日本語 \u{1F600}\n"});
        for (method, params) in [
            ("tools/call", json!({"name": "small", "arguments": args})),
            ("tools/call", json!({"name": "failure"})),
            ("tools/call", json!({"name": "input_required"})),
            ("prompts/list", json!({})),
        ] {
            assert_eq!(a.raw(method, params.clone()), b.raw(method, params), "{v} {method}");
        }
        let big = b.call("rows", json!({}));
        let part = b.call("read_result", json!({"id": id_in(text(&big)), "path": "$.items[7].title"}));
        assert!(text(&part).contains("Row number 7"), "{part}");
        // Laid out over several lines, the answer still has to arrive on one.
        assert_eq!(text(&b.call("pretty", json!({"a": "x\ny"}))), r#"{"a":"x\ny"}"#);
    }
}

#[test]
fn requests_of_the_server_are_answered() {
    let mut server = Server::start(None);
    let mut s = server.session("2025-11-25");
    server.expect("notifications/initialized");
    assert!(s.raw("tools/call", json!({"name": "ask"})).contains("elicitation/create"));
    s.line();
    s.send(&json!({"jsonrpc": "2.0", "id": 2, "result": {"action": "decline"}}));
    server.expect("response");
    // Messages that belong to no request come through a stream of their own.
    let first = s.raw("tools/call", json!({"name": "announce"}));
    assert!((first + &s.line()).contains("notifications/tools/list_changed"));
    drop(s);
    server.expect("delete");
}

#[test]
fn lost_sessions_are_renewed() {
    let mut server = Server::start(None);
    let mut s = server.session("2025-11-25");
    server.expect("session s1");
    s.call("forget", json!({}));
    for i in 0..5 {
        let params = json!({"name": "small", "arguments": {}});
        s.send(&json!({"jsonrpc": "2.0", "id": format!("p{i}"), "method": "tools/call", "params": params}));
    }
    let mut ids: Vec<String> = (0..5)
        .map(|_| {
            let line = s.line();
            let msg: Value = serde_json::from_str(&line).unwrap();
            assert!(msg["result"].is_object(), "{line}");
            msg["id"].as_str().unwrap().to_owned()
        })
        .collect();
    ids.sort();
    assert_eq!(ids, ["p0", "p1", "p2", "p3", "p4"]);
    drop(s);
    let mut sessions = 0;
    loop {
        match server.event().as_str() {
            "delete" => break,
            e => sessions += usize::from(e.starts_with("session")),
        }
    }
    assert_eq!(sessions, 1, "one new session is enough for all requests");
}

#[test]
fn broken_streams_are_resumed_or_reported() {
    let mut server = Server::start(None);
    let mut s = server.session("2025-11-25");
    assert_eq!(text(&s.call("park", json!({"a": 1}))), r#"{"a":1}"#);
    server.expect("resume e1");
    for v in VERSIONS {
        let mut s = server.session(v);
        let why = error(&s.raw("tools/call", json!({"name": "cut"})));
        assert!(why.contains("closed the connection"), "{why}");
        let why = error(&s.raw("tools/call", json!({"name": "html"})));
        assert!(why.contains("text/html") && why.contains("check the URL"), "{why}");
        s.call("small", json!({}));
    }
}

#[test]
fn cancelling_reaches_the_server() {
    for v in VERSIONS {
        let mut server = Server::start(None);
        let mut s = server.session(v);
        s.send(&json!({"jsonrpc": "2.0", "id": "w", "method": "tools/call", "params": {"name": "wait",
            "_meta": if v == "2026-07-28" { json!({"io.modelcontextprotocol/protocolVersion": v}) } else { json!({}) }}}));
        server.expect("waiting");
        s.send(&json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": "w"}}));
        if v == "2026-07-28" {
            assert_eq!(server.event(), "closed", "there is no message for this any more");
        } else {
            server.expect("notifications/cancelled");
            server.expect("closed");
        }
        s.call("small", json!({}));
    }
}

#[test]
fn arguments_are_repeated_in_headers() {
    let mut server = Server::start(None);
    let mut s = server.session("2026-07-28");
    // The client can remember the tool from an earlier run, so nothing has been listed yet.
    let r = s.call("regional", json!({"region": "eu"}));
    assert!(text(&r).contains("eu"), "{r}");
    assert_eq!(server.event(), "mismatch");
    assert!(s.raw("tools/list", json!({})).contains("nextCursor"));
    let page = s.raw("tools/list", json!({"cursor": "2"}));
    assert!(page.contains("regional") && !page.contains("invalid"), "{page}");
    s.call("regional", json!({"region": "eu"}));
    s.call("regional", json!({}));
    drop(s);
    server.child.kill().unwrap();
    assert_eq!(server.event(), "", "only the first call was refused");
}

#[test]
fn credentials_come_from_the_environment() {
    let server = Server::start(Some("hunter2"));
    let mut cmd = server.command(&["--bearer-env", "T"]);
    cmd.env("T", "hunter2");
    Session::start(cmd, "2025-11-25").call("small", json!({}));
    let mut cmd = server.command(&["--header-env", "Authorization=T"]);
    cmd.env("T", "Bearer hunter2");
    Session::start(cmd, "2026-07-28").call("small", json!({}));

    let mut cmd = server.command(&["--bearer-env", "T"]);
    cmd.env("T", "wrong");
    let s = Session::start(cmd, "2025-11-25");
    let why = error(&s.hello);
    assert!(why.contains("401") && why.contains("--bearer-env") && !why.contains("wrong"), "{why}");

    for (args, want) in [
        (&["--bearer-env", "NO_SUCH_VAR"][..], "NO_SUCH_VAR is not set"),
        (&["--header", "authorization: Bearer x"], "--bearer-env"),
        (&["--header", "x"], "Name: value"),
        (&["--", "npx"], "cannot be used with"),
    ] {
        let out = server.command(args).stdin(Stdio::null()).output().unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success() && err.contains(want), "{err}");
    }
}

#[test]
fn redirects_stay_on_the_same_server() {
    let (server, mut other) = (Server::start(None), Server::start(None));
    let start = |target: &str| {
        let mut cmd = TempDir::nowhere().proxy(&["wrap", "--name", "fake", "--no-stats", "--url"]);
        cmd.arg(format!("http://127.0.0.1:{}/to{target}", server.port)).env("NO_PROXY", "127.0.0.1");
        Session::start(cmd, "2025-11-25")
    };
    start("/mcp").call("small", json!({}));
    let why = error(&start(&other.url()).hello);
    assert!(why.contains("307") && why.contains(&other.url()), "{why}");
    other.child.kill().unwrap();
    assert_eq!(other.event(), "", "nothing was sent there");
}

#[test]
fn unreachable_servers_give_errors() {
    let mut server = Server::start(None);
    let cmd = server.command(&[]);
    server.child.kill().unwrap();
    server.child.wait().unwrap();
    let mut s = Session::start(cmd, "2025-11-25");
    assert!(error(&s.hello).contains("cannot reach http://127.0.0.1"), "{}", s.hello);
    let why = error(&s.raw("tools/list", json!({})));
    assert!(why.contains("cannot reach"), "{why}");
    s.send(&json!([{"jsonrpc": "2.0", "id": 1, "method": "ping"}]));
    assert!(s.line().contains("does not support batches"));
}
