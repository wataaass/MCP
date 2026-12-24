//! Small MCP server for the tests. It speaks both the `initialize` generation of the protocol
//! and 2026-07-28, and adds fields that no specification knows. With `--http`, it is a strict
//! Streamable HTTP server that prints its port, and then what happens to it.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};
use std::time::Duration;

use serde_json::{Value, json};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("--linger") {
        // A grandchild that ignores its closed input. It must die with the proxy.
        for i in 0..1200 {
            let _ = std::fs::write(&args[2], i.to_string());
            std::thread::sleep(Duration::from_millis(50));
        }
        return;
    }
    if std::path::Path::new(&args[0]).file_stem().is_some_and(|n| n == "claude") {
        return claude(&args[1..]);
    }
    if args.get(1).map(String::as_str) == Some("--http") {
        return serve();
    }
    if let Ok(file) = std::env::var("FAKE_LINGER") {
        let null = std::process::Stdio::null;
        // Left running on purpose.
        #[allow(clippy::zombie_processes)]
        let _child = std::process::Command::new(&args[0])
            .args(["--linger", &file])
            .stdin(null())
            .stdout(std::process::Stdio::inherit()) // keeps the pipe open after the server exits
            .stderr(null())
            .spawn()
            .expect("grandchild starts");
    }
    for line in std::io::stdin().lock().lines() {
        let Ok(msg) = serde_json::from_str::<Value>(&line.unwrap_or_default()) else { continue };
        for line in answer(&msg) {
            println!("{line}");
        }
    }
}

/// The messages sent back for one message.
fn answer(msg: &Value) -> Vec<String> {
    let Some(id) = msg.get("id") else { return vec![] };
    let p = &msg["params"];
    let mut out = Vec::new();
    let mut result = match msg["method"].as_str() {
        None => return vec![],
        Some("initialize") => json!({"protocolVersion": p["protocolVersion"], "capabilities": {"tools": {}},
            "serverInfo": {"name": "fake", "version": "1"}, "instructions": "Use wisely", "x-unknown": 1}),
        Some("server/discover") => {
            json!({"supportedVersions": ["2026-07-28"], "capabilities": {"tools": {}}})
        }
        Some("tools/list") => list(p["cursor"].as_str()),
        Some("tools/call") => {
            if p["name"] == "ask" {
                // A request from the server must reach the client unchanged.
                out.push(format!(
                    r#"{{"jsonrpc":"2.0","id":{id},"method":"elicitation/create","params":{{"message":"?"}}}}"#
                ));
            }
            if p["name"] == "quit" {
                std::process::exit(7);
            }
            call(p["name"].as_str().unwrap_or_default(), &p["arguments"])
        }
        Some(_) => {
            return vec![format!(
                r#"{{"jsonrpc":"2.0","id":{id},"error":{{"code":-32601,"message":"no such method"}}}}"#
            )];
        }
    };
    if modern(msg) && result.get("resultType").is_none() {
        result["resultType"] = json!("complete");
    }
    out.push(json!({"jsonrpc": "2.0", "id": id, "result": result}).to_string());
    out
}

fn modern(msg: &Value) -> bool {
    msg["params"]["_meta"].get("io.modelcontextprotocol/protocolVersion").is_some()
}

fn list(cursor: Option<&str>) -> Value {
    let tool = |name: &str| {
        json!({"name": name, "inputSchema": {"type": "object"}, "outputSchema": {"type": "object"},
            "annotations": {"readOnlyHint": true, "x-hint": 1}, "x-unknown": {"kept": true}})
    };
    match cursor {
        None => json!({"tools": [tool("small"), tool("rows")], "nextCursor": "2"}),
        Some(_) => json!({"tools": [tool("structured")], "ttlMs": 5}),
    }
}

fn rows() -> Value {
    let rows: Vec<Value> = (0..200)
        .map(|i| {
            json!({"id": 9_007_199_254_740_993_u64 + i, "title": format!("Row number {i}"),
            "state": "open", "url": format!("https://example.com/rows/{i}"),
            "owner": {"login": format!("user{}", i % 7), "avatar_url": "https://example.com/a.png"},
            "body": format!("Body of row {i}. {}", "Some longer text. ".repeat(8))})
        })
        .collect();
    json!({"total": 200, "items": rows})
}

fn call(name: &str, args: &Value) -> Value {
    let text = |s: String| json!({"content": [{"type": "text", "text": s, "x-unknown": 1}]});
    match name {
        "rows" => text(rows().to_string()),
        "structured" => json!({"content": [{"type": "text", "text": rows().to_string()},
            {"type": "image", "data": "AAAA", "mimeType": "image/png"}],
            "structuredContent": rows(), "_meta": {"kept": 1}}),
        "failure" => json!({"content": [{"type": "text", "text": rows().to_string()}], "isError": true}),
        "input_required" => json!({"resultType": "input_required", "inputRequests": {"a": rows()}}),
        _ => json!({"content": [{"type": "text", "text": args.to_string(), "x-unknown": 1},
            {"type": "future-type", "data": 1.5}], "x-unknown": null}),
    }
}

static SESSIONS: AtomicU32 = AtomicU32::new(0);
/// The valid session and its protocol version.
static SESSION: Mutex<Option<(String, String)>> = Mutex::new(None);
static ANNOUNCE: AtomicBool = AtomicBool::new(false);
/// The answer that waits for a resumed stream.
static PARKED: Mutex<String> = Mutex::new(String::new());

fn serve() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    println!("{}", listener.local_addr().unwrap().port());
    for stream in listener.incoming().flatten() {
        std::thread::spawn(move || {
            let _ = exchange(stream);
        });
    }
}

fn exchange(mut out: TcpStream) -> std::io::Result<()> {
    let mut input = BufReader::new(out.try_clone()?);
    let mut line = String::new();
    input.read_line(&mut line)?;
    let mut start = line.split(' ').map(str::to_owned);
    let (verb, path) = (start.next().unwrap_or_default(), start.next().unwrap_or_default());
    let mut headers = HashMap::new();
    loop {
        line.clear();
        input.read_line(&mut line)?;
        let Some((name, value)) = line.trim_end().split_once(": ") else { break };
        headers.insert(name.to_lowercase(), value.to_owned());
    }
    let header = |name: &str| headers.get(name).map(String::as_str);
    let mut body = vec![0; header("content-length").map_or(0, |n| n.parse().unwrap())];
    input.read_exact(&mut body)?;
    let reply = |mut out: TcpStream, status: u16, extra: &str, body: &str| {
        let len = body.len();
        write!(out, "HTTP/1.1 {status} X\r\n{extra}Content-Length: {len}\r\nConnection: close\r\n\r\n{body}")
    };
    let sse =
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream; charset=utf-8\r\nConnection: close\r\n\r\n";

    if let Some(target) = path.strip_prefix("/to") {
        println!("redirect");
        return reply(out, 307, &format!("Location: {target}\r\n"), "");
    }
    if let Ok(token) = std::env::var("FAKE_TOKEN")
        && header("authorization") != Some(&format!("Bearer {token}"))
    {
        let extra = "WWW-Authenticate: Bearer resource_metadata=\"https://example.com\"\r\n";
        return reply(out, 401, extra, "who are you");
    }
    let msg: Value = serde_json::from_slice(&body).unwrap_or_default();
    let method = msg["method"].as_str().unwrap_or_default();
    let tool = msg["params"]["name"].as_str().unwrap_or_default();
    let json = "Content-Type: application/json\r\n";

    if modern(&msg) {
        let version = &msg["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"];
        let region = msg["params"]["arguments"]["region"].as_str();
        let good = header("mcp-protocol-version") == version.as_str()
            && header("mcp-method") == Some(method)
            && (method != "tools/call" || header("mcp-name") == Some(tool))
            && (tool != "regional" || header("mcp-param-region") == region)
            && header("mcp-session-id").is_none();
        if !good {
            println!("mismatch");
            let error = r#"{"jsonrpc":"2.0","error":{"code":-32020,"message":"Header mismatch"}}"#;
            return reply(out, 400, json, error);
        }
    } else if method == "server/discover" {
        return reply(out, 400, "", "what is this");
    } else if method == "initialize" {
        let id = format!("s{}", SESSIONS.fetch_add(1, SeqCst) + 1);
        println!("session {id}");
        let version = msg["params"]["protocolVersion"].as_str().unwrap().to_owned();
        *SESSION.lock().unwrap() = Some((id.clone(), version));
        return reply(out, 200, &format!("{json}Mcp-Session-Id: {id}\r\n"), &answer(&msg)[0]);
    } else {
        let session = SESSION.lock().unwrap().clone();
        if header("mcp-session-id") != session.as_ref().map(|s| s.0.as_str()) {
            return reply(out, 404, "", "");
        }
        if header("mcp-protocol-version") != session.as_ref().map(|s| s.1.as_str()) {
            return reply(out, 400, "", "wrong version");
        }
    }
    if verb == "DELETE" {
        println!("delete");
        return reply(out, 200, "", "");
    }
    if verb == "GET" {
        out.write_all(sse.as_bytes())?;
        if let Some(id) = header("last-event-id") {
            println!("resume {id}");
            return write!(out, "data: {}\n\n", PARKED.lock().unwrap());
        }
        loop {
            if ANNOUNCE.swap(false, SeqCst) {
                let note = r#"{"jsonrpc":"2.0","method":"notifications/tools/list_changed"}"#;
                write!(out, "data: {note}\n\n")?;
            }
            std::thread::sleep(Duration::from_millis(10));
            out.write_all(b":\n")?;
        }
    }
    if msg.get("id").is_none() || method.is_empty() {
        println!("{}", if method.is_empty() { "response" } else { method });
        return reply(out, 202, "", "");
    }
    let mut lines = answer(&msg);
    match tool {
        "forget" => *SESSION.lock().unwrap() = None,
        "announce" => ANNOUNCE.store(true, SeqCst),
        "html" => return reply(out, 200, "Content-Type: text/html\r\n", "<h1>Hello</h1>"),
        "cut" => return write!(out, "{sse}data: {{\"jsonrpc\""),
        "park" => {
            *PARKED.lock().unwrap() = lines.remove(0);
            return write!(out, "{sse}id: e1\nretry: 10\ndata:\n\n");
        }
        "pretty" => {
            let value: Value = serde_json::from_str(&lines[0]).unwrap();
            lines[0] = serde_json::to_string_pretty(&value).unwrap().replace('\n', "\r\ndata: ");
        }
        "wait" => {
            println!("waiting");
            out.write_all(sse.as_bytes())?;
            while out.write_all(b":\n").is_ok() {
                std::thread::sleep(Duration::from_millis(10));
            }
            println!("closed");
            return Ok(());
        }
        _ => {}
    }
    if method == "tools/list" {
        if modern(&msg) && msg["params"].get("cursor").is_some() {
            let mut value: Value = serde_json::from_str(&lines[0]).unwrap();
            for (name, header) in [("regional", "Region"), ("invalid", "not a name")] {
                let schema = json!({"properties": {"region": {"type": "string", "x-mcp-header": header}}});
                let tools = value["result"]["tools"].as_array_mut().unwrap();
                // Long enough for lazy mode to hide it.
                let about = format!("Look up a region. {}", "More about regions. ".repeat(600));
                tools.push(json!({"name": name, "description": about, "inputSchema": schema}));
            }
            lines[0] = value.to_string();
        }
        return reply(out, 200, json, &lines[0]);
    }
    out.write_all(sse.as_bytes())?;
    lines.iter().try_for_each(|l| write!(out, "event: message\r\ndata: {l}\r\n\r\n"))
}

/// Stands in for `claude mcp add-json` and `claude mcp remove`, when called by that name.
fn claude(args: &[String]) {
    let path = std::path::PathBuf::from(std::env::var("CLAUDE_CONFIG_DIR").unwrap()).join(".claude.json");
    let mut root: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let [_, verb, "-s", scope, name, ..] = args[..] else { panic!("{args:?}") };
    let place = match scope {
        "user" => &mut root,
        _ => {
            // The same folder can be written in several ways, above all on Windows.
            let here = std::env::current_dir().unwrap().canonicalize().unwrap();
            let projects = root["projects"].as_object_mut().unwrap();
            let is_here = |dir: &str| std::fs::canonicalize(dir).is_ok_and(|d| d == here);
            projects.iter_mut().find(|(dir, _)| is_here(dir)).expect("a known project").1
        }
    };
    let servers = place["mcpServers"].as_object_mut().unwrap();
    let fail = |why: &str| {
        eprintln!("{why}");
        std::process::exit(1);
    };
    if verb == "remove" {
        if servers.remove(name).is_none() {
            fail("no such server");
        }
    } else {
        assert_eq!((verb, args[5]), ("add-json", "-"));
        let entry: Value = serde_json::from_reader(std::io::stdin()).unwrap();
        if servers.contains_key(name) {
            fail("already exists");
        }
        if std::env::var_os("FAKE_REFUSES").is_some() && entry["args"][0] == "wrap" {
            fail("not today");
        }
        servers.insert(name.to_owned(), entry);
    }
    std::fs::write(path, root.to_string()).unwrap();
}
