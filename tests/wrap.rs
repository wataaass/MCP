//! Drives the real binary in front of `examples/fake_server.rs`.

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const BIN: &str = env!("CARGO_BIN_EXE_resultlens");
const VERSIONS: [&str; 3] = ["2025-06-18", "2025-11-25", "2026-07-28"];

fn fake() -> PathBuf {
    let name = format!("fake_server{}", std::env::consts::EXE_SUFFIX);
    PathBuf::from(BIN).parent().unwrap().join("examples").join(name)
}

/// A folder that is removed at the end of the test.
struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> TempDir {
        let dir = std::env::temp_dir().join(format!("resultlens-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        TempDir(dir)
    }

    /// The proxy, with its settings and statistics in this folder instead of the user's.
    fn proxy(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(BIN);
        cmd.args(args).env("XDG_CONFIG_HOME", &self.0).env("XDG_STATE_HOME", &self.0);
        cmd
    }

    fn configure(&self, text: &str) {
        std::fs::create_dir_all(self.0.join("resultlens")).unwrap();
        std::fs::write(self.0.join("resultlens/config.toml"), text).unwrap();
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Session {
    child: Child,
    input: Option<ChildStdin>,
    output: BufReader<ChildStdout>,
    version: &'static str,
    next: u64,
    hello: String,
}

impl Session {
    fn start(mut cmd: Command, version: &'static str) -> Session {
        let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        let input = child.stdin.take();
        let output = BufReader::new(child.stdout.take().unwrap());
        let mut s = Session { child, input, output, version, next: 0, hello: String::new() };
        s.hello = if version == "2026-07-28" {
            s.raw("server/discover", json!({}))
        } else {
            let hello = s.raw("initialize", json!({"protocolVersion": version, "capabilities": {}}));
            s.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
            hello
        };
        s
    }

    fn direct(version: &'static str) -> Session {
        Session::start(Command::new(fake()), version)
    }

    fn wrapped(version: &'static str) -> Session {
        // No settings folder exists here, so the defaults apply.
        let nowhere = TempDir(std::env::temp_dir().join("resultlens-no-such-folder"));
        let mut cmd = nowhere.proxy(&["wrap", "--name", "fake", "--no-stats", "--"]);
        cmd.arg(fake());
        Session::start(cmd, version)
    }

    fn send(&mut self, msg: &Value) {
        let input = self.input.as_mut().unwrap();
        writeln!(input, "{msg}").unwrap();
        input.flush().unwrap();
    }

    fn line(&mut self) -> String {
        let mut line = String::new();
        self.output.read_line(&mut line).unwrap();
        line
    }

    /// Sends a request and returns the next line, byte for byte.
    fn raw(&mut self, method: &str, mut params: Value) -> String {
        if self.version == "2026-07-28" {
            params["_meta"] = json!({"io.modelcontextprotocol/protocolVersion": self.version,
                "io.modelcontextprotocol/clientCapabilities": {}});
        }
        self.next += 1;
        self.send(&json!({"jsonrpc": "2.0", "id": self.next, "method": method, "params": params}));
        self.line()
    }

    fn call(&mut self, tool: &str, arguments: Value) -> Value {
        let line = self.raw("tools/call", json!({"name": tool, "arguments": arguments}));
        let msg: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(msg["id"], self.next);
        msg["result"].clone()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.input = None;
        let _ = self.child.wait();
    }
}

fn text(result: &Value) -> &str {
    result["content"][0]["text"].as_str().unwrap()
}

fn id_in(digest: &str) -> String {
    digest.split("id \"").nth(1).unwrap().split('"').next().unwrap().to_owned()
}

#[test]
fn small_traffic_is_byte_identical() {
    for v in VERSIONS {
        let (mut a, mut b) = (Session::direct(v), Session::wrapped(v));
        assert_eq!(a.hello, b.hello, "{v}");
        let args = json!({"n": 12_345_678_901_234_567_890_u64, "f": 1e300, "s": "日本語 \u{1F600}\n"});
        for (method, params) in [
            ("tools/call", json!({"name": "small", "arguments": args})),
            ("tools/call", json!({"name": "failure"})),
            ("tools/call", json!({"name": "input_required"})),
            ("resources/list", json!({})),
        ] {
            assert_eq!(a.raw(method, params.clone()), b.raw(method, params), "{v} {method}");
        }
    }
}

#[test]
fn list_gains_the_reader_on_the_last_page() {
    for v in VERSIONS {
        let (mut a, mut b) = (Session::direct(v), Session::wrapped(v));
        let mut names = Vec::new();
        for params in [json!({}), json!({"cursor": "2"})] {
            let mut want: Value = serde_json::from_str(&a.raw("tools/list", params.clone())).unwrap();
            let mut got: Value = serde_json::from_str(&b.raw("tools/list", params)).unwrap();
            let tools = got["result"]["tools"].as_array_mut().unwrap();
            names.extend(tools.iter().map(|t| t["name"].as_str().unwrap().to_owned()));
            tools.retain(|t| t["name"] != "read_result");
            for t in want["result"]["tools"].as_array_mut().unwrap() {
                t.as_object_mut().unwrap().remove("outputSchema");
            }
            assert_eq!(want, got);
        }
        assert_eq!(names, ["small", "rows", "structured", "read_result"]);
    }
}

#[test]
fn large_results_are_condensed_and_readable() {
    for v in VERSIONS {
        let mut s = Session::wrapped(v);
        let big = s.call("rows", json!({}));
        let digest = text(&big).to_owned();
        assert!(digest.len() < 8000, "{}", digest.len());
        assert!(digest.contains("$: total=200") && digest.contains("state=open"), "{digest}");
        assert!(digest.contains("0|9007199254740993|user0|Row number 0\n"), "{digest}");
        assert_eq!(big.get("resultType").is_some(), v == "2026-07-28");
        assert_eq!(big["content"][0]["x-unknown"], 1);

        let id = id_in(&digest);
        let r = s.call("read_result", json!({"id": id, "path": "$.items[199].body"}));
        assert!(text(&r).contains("Body of row 199."), "{r}");
        assert_eq!(r.get("resultType").is_some(), v == "2026-07-28");
        let r = s.call("read_result", json!({"id": id, "path": "$.nope"}));
        assert_eq!(r["isError"], true);
        assert!(text(&r).contains("items, total"), "{r}");
        let r = s.call("read_result", json!({"id": "fake-zzz9"}));
        assert_eq!(r["isError"], true);
    }
}

#[test]
fn structured_content_is_condensed_too() {
    let mut s = Session::wrapped("2025-11-25");
    let r = s.call("structured", json!({}));
    assert!(r.get("structuredContent").is_none());
    assert_eq!(r["content"].as_array().unwrap().len(), 2, "the duplicate text is gone");
    assert_eq!(r["content"][1]["type"], "image");
    assert_eq!(r["_meta"]["kept"], 1);
    assert!(text(&r).contains("Row number 0"));
}

#[test]
fn server_requests_reach_the_client() {
    let mut s = Session::wrapped("2025-11-25");
    // The server asks with the same id the client used; the two must not be confused.
    let first = s.raw("tools/call", json!({"name": "ask"}));
    assert!(first.contains("elicitation/create"));
    assert!(s.line().contains("future-type"));
}

#[test]
fn exit_code_and_missing_command() {
    let mut s = Session::wrapped("2025-11-25");
    assert_eq!(s.raw("tools/call", json!({"name": "quit"})), "");
    assert_eq!(s.child.wait().unwrap().code(), Some(7));

    let out = TempDir::new("missing")
        .proxy(&["wrap", "--name", "x", "--", "no-such-command-xyz"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("no-such-command-xyz"));
}

#[test]
fn policy_and_statistics_end_to_end() {
    let dir = TempDir::new("policy");
    dir.configure("[policy]\ndeny = [\"fake.structured\"]\n");
    let mut cmd = dir.proxy(&["wrap", "--name", "fake", "--read-only", "--"]);
    cmd.arg(fake());
    let mut s = Session::start(cmd, "2025-11-25");
    let mut names = Vec::new();
    for params in [json!({}), json!({"cursor": "2"})] {
        let page: Value = serde_json::from_str(&s.raw("tools/list", params)).unwrap();
        let tools = page["result"]["tools"].as_array().unwrap().clone();
        names.extend(tools.iter().map(|t| t["name"].as_str().unwrap().to_owned()));
    }
    assert_eq!(names, ["small", "rows", "read_result"]);
    for tool in ["structured", "unlisted"] {
        let r = s.call(tool, json!({}));
        assert!(r["isError"] == true && text(&r).contains("resultlens blocked"), "{r}");
    }
    let big = s.call("rows", json!({}));
    s.call("read_result", json!({"id": id_in(text(&big)), "path": "$.items[0]"}));
    s.call("small", json!({"secret": "hunter2"}));
    drop(s);

    let out = dir.proxy(&["stats"]).output().unwrap();
    let out = String::from_utf8(out.stdout).unwrap();
    let row = |name: &str| {
        let line = out.lines().find(|l| l.starts_with(name)).unwrap_or_else(|| panic!("{name}\n{out}"));
        line.split_whitespace().map(str::to_owned).collect::<Vec<_>>()
    };
    assert_eq!(row("fake.rows")[1..5], ["1", "1", "1", "0"], "{out}");
    assert_eq!(row("fake.structured")[4], "1", "{out}");
    assert_eq!(row("total")[1..5], ["2", "1", "1", "2"], "{out}");
    let saved = std::fs::read_to_string(dir.0.join("resultlens/stats.jsonl")).unwrap();
    assert!(!saved.contains("hunter2") && !saved.contains("Row number"), "{saved}");
}

#[test]
fn bad_settings_stop_the_proxy() {
    let dir = TempDir::new("badconfig");
    dir.configure("[policy]\ndeny = [\"delete_*\"]\n");
    let mut cmd = dir.proxy(&["wrap", "--name", "fake", "--"]);
    let out = cmd.arg(fake()).stdin(Stdio::null()).output().unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.code() == Some(1) && err.contains("config.toml") && err.contains("*.delete_*"),
        "{err}"
    );
}

/// Starts a server with a grandchild, stops the proxy with `stop`, and checks nothing survives.
fn leaves_nothing_behind(name: &str, stop: impl FnOnce(&mut Session)) {
    let dir = TempDir::new(name);
    let file = dir.0.join("alive");
    let mut cmd = dir.proxy(&["wrap", "--name", "x", "--"]);
    cmd.arg(fake()).env("FAKE_LINGER", &file);
    let mut s = Session::start(cmd, "2025-11-25");
    let started = Instant::now();
    while !file.exists() {
        assert!(started.elapsed() < Duration::from_secs(10), "grandchild never started");
        std::thread::sleep(Duration::from_millis(20));
    }
    let started = Instant::now();
    stop(&mut s);
    s.child.wait().unwrap();
    assert!(started.elapsed() < Duration::from_secs(3), "shutdown was slow");
    std::thread::sleep(Duration::from_millis(200));
    let before = std::fs::read_to_string(&file).unwrap();
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(before, std::fs::read_to_string(&file).unwrap(), "grandchild is still running");
}

#[test]
fn no_process_left_after_input_closes() {
    leaves_nothing_behind("eof", |s| s.input = None);
}

#[test]
fn no_process_left_after_the_server_quits() {
    leaves_nothing_behind("quit", |s| {
        s.send(&json!({"jsonrpc": "2.0", "id": 99, "method": "tools/call", "params": {"name": "quit"}}));
    });
}

#[cfg(unix)]
#[test]
fn no_process_left_after_sigterm() {
    leaves_nothing_behind("term", |s| {
        Command::new("kill").arg(s.child.id().to_string()).status().unwrap();
    });
}
