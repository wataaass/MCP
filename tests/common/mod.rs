//! What the integration tests share.
#![allow(dead_code)] // each test file uses a part of it

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use serde_json::{Value, json};

pub const BIN: &str = env!("CARGO_BIN_EXE_resultlens");
pub const VERSIONS: [&str; 3] = ["2025-06-18", "2025-11-25", "2026-07-28"];

pub fn fake() -> PathBuf {
    let name = format!("fake_server{}", std::env::consts::EXE_SUFFIX);
    PathBuf::from(BIN).parent().unwrap().join("examples").join(name)
}

/// A folder that is removed at the end of the test.
pub struct TempDir(pub PathBuf);

impl TempDir {
    pub fn new(name: &str) -> TempDir {
        let dir = std::env::temp_dir().join(format!("resultlens-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        TempDir(dir)
    }

    /// Without a settings file, so the defaults apply.
    pub fn nowhere() -> TempDir {
        TempDir(std::env::temp_dir().join("resultlens-no-such-folder"))
    }

    /// The proxy, with its settings and statistics in this folder instead of the user's.
    pub fn proxy(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(BIN);
        cmd.args(args).env("XDG_CONFIG_HOME", &self.0).env("XDG_STATE_HOME", &self.0);
        cmd
    }

    pub fn configure(&self, text: &str) {
        std::fs::create_dir_all(self.0.join("resultlens")).unwrap();
        std::fs::write(self.0.join("resultlens/config.toml"), text).unwrap();
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub struct Session {
    pub child: Child,
    pub input: Option<ChildStdin>,
    pub output: BufReader<ChildStdout>,
    version: &'static str,
    next: u64,
    pub hello: String,
}

impl Session {
    pub fn start(mut cmd: Command, version: &'static str) -> Session {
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

    pub fn direct(version: &'static str) -> Session {
        Session::start(Command::new(fake()), version)
    }

    pub fn wrapped(version: &'static str) -> Session {
        let mut cmd = TempDir::nowhere().proxy(&["wrap", "--name", "fake", "--no-stats", "--"]);
        cmd.arg(fake());
        Session::start(cmd, version)
    }

    pub fn send(&mut self, msg: &Value) {
        let input = self.input.as_mut().unwrap();
        writeln!(input, "{msg}").unwrap();
        input.flush().unwrap();
    }

    pub fn line(&mut self) -> String {
        let mut line = String::new();
        self.output.read_line(&mut line).unwrap();
        line
    }

    /// Sends a request and returns the next line, byte for byte.
    pub fn raw(&mut self, method: &str, mut params: Value) -> String {
        if self.version == "2026-07-28" {
            params["_meta"] = json!({"io.modelcontextprotocol/protocolVersion": self.version,
                "io.modelcontextprotocol/clientCapabilities": {}});
        }
        self.next += 1;
        self.send(&json!({"jsonrpc": "2.0", "id": self.next, "method": method, "params": params}));
        self.line()
    }

    pub fn call(&mut self, tool: &str, arguments: Value) -> Value {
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

pub fn text(result: &Value) -> &str {
    result["content"][0]["text"].as_str().unwrap()
}

pub fn id_in(digest: &str) -> String {
    digest.split("id \"").nth(1).unwrap().split('"').next().unwrap().to_owned()
}

/// Stops the server at the end of the test.
pub struct Server {
    pub child: Child,
    log: BufReader<ChildStdout>,
    pub port: String,
}

impl Server {
    pub fn start(token: Option<&str>) -> Server {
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

    pub fn event(&mut self) -> String {
        let mut line = String::new();
        self.log.read_line(&mut line).unwrap();
        line.trim().to_owned()
    }

    /// Reads events up to this one; the test hangs if it never comes.
    pub fn expect(&mut self, event: &str) {
        while self.event() != event {}
    }

    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}/mcp", self.port)
    }

    pub fn command(&self, args: &[&str]) -> Command {
        let dir = TempDir::nowhere();
        let mut cmd = dir.proxy(&["wrap", "--name", "fake", "--no-stats", "--url"]);
        cmd.arg(self.url()).args(args).env("NO_PROXY", "127.0.0.1");
        cmd
    }

    pub fn session(&self, version: &'static str) -> Session {
        Session::start(self.command(&[]), version)
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
