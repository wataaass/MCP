//! Small stdio MCP server for the tests. It speaks both the `initialize` generation of the
//! protocol and 2026-07-28, and adds fields that no specification knows.

use std::io::{BufRead, Write};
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
    let mut out = std::io::stdout();
    for line in std::io::stdin().lock().lines() {
        let Ok(msg) = serde_json::from_str::<Value>(&line.unwrap_or_default()) else { continue };
        let Some(id) = msg.get("id") else { continue };
        let p = &msg["params"];
        let modern = p["_meta"].get("io.modelcontextprotocol/protocolVersion").is_some();
        let result = match msg["method"].as_str().unwrap_or_default() {
            "initialize" => json!({"protocolVersion": p["protocolVersion"], "capabilities": {"tools": {}},
                "serverInfo": {"name": "fake", "version": "1"}, "instructions": "Use wisely", "x-unknown": 1}),
            "server/discover" => json!({"supportedVersions": ["2026-07-28"], "capabilities": {"tools": {}}}),
            "tools/list" => list(p["cursor"].as_str()),
            "tools/call" => {
                if p["name"] == "ask" {
                    // A request from the server must reach the client unchanged.
                    println!(
                        r#"{{"jsonrpc":"2.0","id":{id},"method":"elicitation/create","params":{{"message":"?"}}}}"#
                    );
                }
                if p["name"] == "quit" {
                    std::process::exit(7);
                }
                call(p["name"].as_str().unwrap_or_default(), &p["arguments"])
            }
            _ => {
                writeln!(
                    out,
                    r#"{{"jsonrpc":"2.0","id":{id},"error":{{"code":-32601,"message":"no such method"}}}}"#
                )
                .unwrap();
                continue;
            }
        };
        let mut result = result;
        if modern && result.get("resultType").is_none() {
            result["resultType"] = json!("complete");
        }
        writeln!(out, "{}", json!({"jsonrpc": "2.0", "id": id, "result": result})).unwrap();
    }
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
