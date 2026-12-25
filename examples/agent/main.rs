//! Benchmark with a real model: does it still find the right answer, and what does that take?
//!
//! `cargo run --release --example agent [RUNS [CONDITION]] [hard]` asks Claude Code (Haiku) each question under each
//! condition, and prints docs/AGENT.md. This uses up your plan or credit. `-- --server` is the MCP server
//! that it works with; all data is made up.

#[path = "../data/mod.rs"]
mod data;
mod hard;

use std::collections::BTreeMap;
use std::io::{BufRead, Write};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use serde_json::{Value, json};

/// Questions asked at the same time.
const PARALLEL: usize = 6;
const LIMIT: Duration = Duration::from_secs(240);

const SYSTEM: &str = "You work for a shop and answer questions with the tools you have. \
    Do not guess. End your reply with a line of the form `ANSWER: ...` that holds nothing but the answer.";

const CONDITIONS: [(&str, Option<&[&str]>); 3] =
    [("直結", None), ("`wrap`", Some(&[])), ("`wrap --lazy`", Some(&["--lazy"]))];

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let hard = args.last().is_some_and(|a| a == "hard");
    args.truncate(args.len() - usize::from(hard));
    if args.first().is_some_and(|a| a == "--server") {
        return serve(hard);
    }
    let runs = args.first().map_or(1, |n| n.parse().expect("a number of runs"));
    // `wrap` leaves out the other two.
    let only = args.get(1);
    let chosen: Vec<usize> = (0..CONDITIONS.len())
        .filter(|&c| only.is_none_or(|o| CONDITIONS[c].0.trim_matches('`') == o))
        .collect();
    assert!(!chosen.is_empty(), "no such condition");
    let tasks = if hard { hard::tasks() } else { tasks() };
    let chosen = &chosen;
    let jobs: Vec<_> = (0..runs)
        .flat_map(|run| (0..tasks.len()).flat_map(move |t| chosen.iter().map(move |&c| (run, t, c))))
        .collect();
    let next = AtomicUsize::new(0);
    let results = Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for _ in 0..PARALLEL {
            s.spawn(|| {
                while let Some(&(run, t, c)) = jobs.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let outcome = ask(&tasks[t], CONDITIONS[c].1, hard, &format!("{t}-{c}-{run}"));
                    let (right, note) = (outcome.right, &outcome.note);
                    eprintln!("{run} {t} {}: {right} {} {note}", CONDITIONS[c].0, outcome.input);
                    results.lock().unwrap().push((t, c, outcome));
                }
            });
        }
    });
    print!("{}", report(&tasks, runs, chosen, &results.into_inner().unwrap()));
}

struct Task {
    kind: &'static str,
    question: String,
    answer: String,
}

fn tasks() -> Vec<Task> {
    let list = data::issues(30);
    let issue = |i: usize| &list["items"][i];
    let orders = data::orders(400);
    let rows = orders["rows"].as_array().unwrap();
    let amount = |r: &&Value| (r["amount"].as_f64().unwrap() * 100.0) as i64;
    let top = rows.iter().max_by_key(amount).unwrap();
    let refunds = rows.iter().filter(|r| r["status"] == "refunded" && r["warehouse"] == "north").count();
    let page = data::blocks(60);
    let login = |v: &Value| v["login"].as_str().unwrap().to_owned();
    let assigned = (0..30).find(|&i| !issue(i)["assignee"].is_null()).unwrap();
    let unassigned = (0..30).filter(|&i| issue(i)["assignee"].is_null()).count();
    let task = |kind, question: String, answer: &str| Task { kind, question, answer: answer.to_owned() };
    vec![
        task("一覧から1件", "What is the title of issue 893?".into(), issue(7)["title"].as_str().unwrap()),
        task("一覧を数える", "How many of the open issues have no assignee?".into(), &unassigned.to_string()),
        task(
            "1件の本文",
            "What are the last five words of the body of issue 885?".into(),
            &issue(15)["body"].as_str().unwrap().rsplitn(6, ' ').take(5).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join(" "),
        ),
        task(
            "大きな表の1行",
            "What is the internal note of order 10321?".into(),
            rows[321]["internal_note"].as_str().unwrap(),
        ),
        task("大きな表の最大", "Which order has the highest amount? Give its order id.".into(), &top["order_id"].to_string()),
        task(
            "大きな表を数える",
            "How many orders of the north warehouse were refunded?".into(),
            &refunds.to_string(),
        ),
        task("長いログ", "The last deployment of the shop failed because of a migration. Which one? Answer with its number only.".into(), "0042"),
        task("深い設定", "What is PAYMENT_TIMEOUT set to in the settings, and for which service? Answer as `service value`.".into(), "svc31 45s"),
        task(
            "文書の見出し",
            "What is the third heading of the handbook page?".into(),
            page["results"][16]["heading_2"]["rich_text"][0]["plain_text"].as_str().unwrap(),
        ),
        task(
            "調べて書き込む",
            format!("Add the comment `checked` to the newest issue that has an assignee, and mention that person's team in the comment, as in `checked, team: NAME`. What is the id of the new comment? (The assignee should be {}.)", login(&issue(assigned)["assignee"])),
            &format!("c-{}-violet", 900 - assigned),
        ),
    ]
}

struct Outcome {
    right: bool,
    /// Everything the model read, over all turns.
    input: u64,
    turns: u64,
    cost: f64,
    /// The answer if it was wrong, or what went wrong.
    note: String,
}

fn ask(task: &Task, proxy: Option<&[&str]>, hard: bool, name: &str) -> Outcome {
    let me = std::env::current_exe().unwrap();
    let mut server = vec![me.to_str().unwrap().to_owned(), "--server".to_owned()];
    if hard {
        server.push("hard".into());
    }
    let mut line: Vec<String> = Vec::new();
    if let Some(flags) = proxy {
        // Built next to the examples.
        let bin = me
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join(format!("resultlens{}", std::env::consts::EXE_SUFFIX));
        line.push(bin.to_str().unwrap().to_owned());
        line.extend(["wrap", "--no-stats", "--name", "shop"].map(str::to_owned));
        line.extend(flags.iter().map(|f| (*f).to_owned()));
        line.push("--".into());
    }
    line.extend(server);
    let config = json!({"mcpServers": {"shop": {"command": line[0], "args": line[1..]}}}).to_string();
    let mut child = Command::new("claude")
        .args(["-p", &task.question, "--model", "haiku", "--system-prompt", SYSTEM, "--tools", ""])
        .args(["--mcp-config", &config, "--strict-mcp-config", "--allowedTools", "mcp__shop"])
        .args(["--output-format", "stream-json", "--verbose", "--no-session-persistence"])
        .current_dir(std::env::temp_dir())
        // Like a client that loads all tools at once and passes on results of any size.
        .env("ENABLE_TOOL_SEARCH", "false")
        .env("MAX_MCP_OUTPUT_TOKENS", "500000")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("claude can be started");
    let pid = child.stdout.take().unwrap();
    let reader = std::thread::spawn(move || std::io::read_to_string(pid).unwrap_or_default());
    let start = std::time::Instant::now();
    while child.try_wait().unwrap().is_none() {
        if start.elapsed() > LIMIT {
            let _ = child.kill();
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let log = reader.join().unwrap();
    // To see afterwards what went wrong.
    if let Some(folder) = std::env::var_os("AGENT_LOG") {
        std::fs::write(std::path::Path::new(&folder).join(format!("{name}.jsonl")), &log).unwrap();
    }
    let out: Value = serde_json::from_str(log.lines().last().unwrap_or_default()).unwrap_or(Value::Null);
    let text = out["result"].as_str().unwrap_or("no result");
    let answer = text.rsplit("ANSWER:").next().unwrap_or_default();
    let plain = |s: &str| {
        s.to_lowercase()
            .replace(['`', '*', '"', ',', '.', ':', '$', '€'], " ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    };
    let right = text.contains("ANSWER:") && plain(answer) == plain(&task.answer);
    let usage = |key: &str| out["usage"][key].as_u64().unwrap_or(0);
    Outcome {
        right,
        input: usage("input_tokens")
            + usage("cache_read_input_tokens")
            + usage("cache_creation_input_tokens"),
        turns: out["num_turns"].as_u64().unwrap_or(0),
        cost: out["total_cost_usd"].as_f64().unwrap_or(0.0),
        note: if right { String::new() } else { format!("{} [want {}]", answer.trim(), task.answer) },
    }
}

fn report(tasks: &[Task], runs: usize, chosen: &[usize], results: &[(usize, usize, Outcome)]) -> String {
    let mut cells: BTreeMap<(usize, usize), Vec<&Outcome>> = BTreeMap::new();
    for (t, c, o) in results {
        cells.entry((*t, *c)).or_default().push(o);
    }
    let mean =
        |of: &[&Outcome], f: &dyn Fn(&Outcome) -> f64| of.iter().map(|o| f(o)).sum::<f64>() / of.len() as f64;
    let right = |of: &[&Outcome]| format!("{}/{}", of.iter().filter(|o| o.right).count(), of.len());
    let mut out = format!(
        "# ベンチマーク（段3: 実際の AI）\n\n\
         `cargo run --release --example agent {runs} > docs/AGENT.md` で作り直す。Claude Code の Haiku が、\
         架空の店のデータと30個のツールを持つサーバーを使って、{}問に各{runs}回答えた。\n\n\
         | 条件 | 正解 | 読んだトークン（平均） | ターン | 費用（平均） |\n|---|---:|---:|---:|---:|\n",
        tasks.len()
    );
    for &c in chosen {
        let name = CONDITIONS[c].0;
        let all: Vec<&Outcome> = results.iter().filter(|r| r.1 == c).map(|r| &r.2).collect();
        out += &format!(
            "| {name} | {} | {:.0} | {:.1} | ${:.4} |\n",
            right(&all),
            mean(&all, &|o| o.input as f64),
            mean(&all, &|o| o.turns as f64),
            mean(&all, &|o| o.cost)
        );
    }
    out += "\n問題ごと（正解、読んだトークンの平均）:\n\n| 問題 |";
    chosen.iter().for_each(|&c| out += &format!(" {} |", CONDITIONS[c].0));
    out += &format!("\n|---|{}\n", "---:|".repeat(chosen.len()));
    for (t, task) in tasks.iter().enumerate() {
        out += &format!("| {} |", task.kind);
        for &c in chosen {
            let of = &cells[&(t, c)];
            out += &format!(" {}、{:.0} |", right(of), mean(of, &|o| o.input as f64));
        }
        out += "\n";
    }
    out + TAIL
}

const TAIL: &str = "
読み方:

- 「読んだトークン」は、全ターンの入力の合計（キャッシュから読んだ分も含む）。
- どの条件でも、ツール検索を切り、大きな結果をファイルに退避させない設定にした。すべての定義と結果をそのまま AI に渡すクライアントに近い。
  遅延読み込みと退避を備えるクライアントを標準の設定で使う場合、差はこれより小さい。
- モデルは1つ、回数も少ないので、正解数の小さな差には意味がない。全条件で満点に近いときは、問題がやさしく、差を測れていない。
- 費用は、同じ問題を繰り返すとキャッシュが効いて下がるので、目安にとどまる。
";

/// A stdio MCP server with a few useful tools among many others.
fn serve(hard: bool) {
    let tools = tools(hard);
    for line in std::io::stdin().lock().lines() {
        let Ok(msg) = serde_json::from_str::<Value>(&line.unwrap()) else { continue };
        let Some(id) = msg.get("id") else { continue };
        let p = &msg["params"];
        let result = match msg["method"].as_str() {
            Some("initialize") => {
                json!({"protocolVersion": p["protocolVersion"], "capabilities": {"tools": {}},
                "serverInfo": {"name": "shop", "version": "1"}})
            }
            Some("tools/list") => json!({"tools": tools}),
            Some("tools/call") => match answer(hard, p["name"].as_str().unwrap_or_default(), &p["arguments"])
            {
                Ok(text) => json!({"content": [{"type": "text", "text": text}]}),
                Err(text) => json!({"content": [{"type": "text", "text": text}], "isError": true}),
            },
            _ => json!({}),
        };
        println!("{}", json!({"jsonrpc": "2.0", "id": id, "result": result}));
        std::io::stdout().flush().unwrap();
    }
}

fn answer(hard: bool, name: &str, args: &Value) -> Result<String, String> {
    let known = if hard { hard::call(name, args) } else { None };
    known.unwrap_or_else(|| call(name, args))
}

fn call(name: &str, args: &Value) -> Result<String, String> {
    let need = |key: &str| {
        let v = &args[key];
        let text = v.as_str().map(str::to_owned).or_else(|| v.as_u64().map(|n| n.to_string()));
        text.ok_or(format!("invalid arguments: {key} is required"))
    };
    Ok(match name {
        "list_issues" => data::issues(30).to_string(),
        "get_issue" => {
            let (number, list) = (need("issue_number")?, data::issues(30));
            let found = list["items"]
                .as_array()
                .unwrap()
                .iter()
                .find(|i| i["number"].as_u64() == number.parse().ok());
            found.ok_or("no such issue")?.to_string()
        }
        "add_issue_comment" => {
            let (number, body) = (need("issue_number")?, need("body")?);
            let team = if body.contains("violet") { "violet" } else { "none" };
            json!({"id": format!("c-{number}-{team}"), "body": body}).to_string()
        }
        "get_member" => json!({"login": need("login")?, "team": "violet", "active": true}).to_string(),
        "list_orders" => data::orders(400).to_string(),
        "get_deployment_log" => {
            need("service")?;
            data::log(3000)
        }
        "get_settings" => data::settings(120).to_string(),
        "list_pages" => {
            json!({"pages": [{"page_id": "p-1", "title": "Handbook"}, {"page_id": "p-2", "title": "Prices"}]})
                .to_string()
        }
        "get_page_blocks" => {
            need("page_id")?;
            data::blocks(60).to_string()
        }
        _ => json!({"ok": true, "items": []}).to_string(),
    })
}

fn tools(hard: bool) -> Vec<Value> {
    let tool = |name: &str, about: &str, read: bool, params: Value, required: &[&str]| {
        // Without the last part, Claude Code moves large results to a file.
        json!({"name": name, "description": about, "annotations": {"readOnlyHint": read},
            "_meta": {"anthropic/maxResultSizeChars": 500_000},
            "inputSchema": {"type": "object", "properties": params, "required": required}})
    };
    let text = |about: &str| json!({"type": "string", "description": about});
    let number = json!({"type": "integer", "description": "Number of the issue, as shown in its address"});
    let mut out = vec![
        tool(
            "list_issues",
            "List the open issues of the shop, newest first. Returns all fields of each issue.",
            true,
            json!({}),
            &[],
        ),
        tool(
            "get_issue",
            "Get one issue with its full body.",
            true,
            json!({"issue_number": number}),
            &["issue_number"],
        ),
        tool(
            "add_issue_comment",
            "Add a comment to an issue. Returns the id of the comment.",
            false,
            json!({"issue_number": number, "body": text("Text of the comment, in Markdown")}),
            &["issue_number", "body"],
        ),
        tool(
            "get_member",
            "Look up a member of staff, with their team.",
            true,
            json!({"login": text("Login name")}),
            &["login"],
        ),
        tool(
            "list_orders",
            "List the 400 most recent orders. Returns all fields of each order.",
            true,
            json!({}),
            &[],
        ),
        tool(
            "get_deployment_log",
            "Get the full log of the last deployment of a service.",
            true,
            json!({"service": text("Name of the service, such as shop")}),
            &["service"],
        ),
        tool("get_settings", "Get the settings of all services as one JSON document.", true, json!({}), &[]),
        tool("list_pages", "List the pages of the internal wiki, with their ids.", true, json!({}), &[]),
        tool(
            "get_page_blocks",
            "Get the contents of a wiki page as a list of blocks.",
            true,
            json!({"page_id": text("Id of the page")}),
            &["page_id"],
        ),
    ];
    if hard {
        out = hard::tools(tool);
    }
    // Tools nobody needs here, with definitions of the usual size.
    for thing in ["invoice", "supplier", "coupon", "shipment", "return", "campaign", "warehouse"] {
        let filter = json!({
            "query": text(&format!("Words to look for in the {thing}. Supports quotes for exact phrases and a minus sign to leave out words")),
            "status": {"type": "string", "enum": ["draft", "active", "closed", "archived"], "description": "Only return entries in this state. By default, all but archived entries are returned"},
            "created_after": text("Only return entries that were created after this time, as an ISO 8601 date such as 2026-11-30"),
            "sort": {"type": "string", "enum": ["created", "updated", "name"], "description": "Field to sort by, in descending order"},
            "page_size": {"type": "integer", "minimum": 1, "maximum": 100, "description": "Number of entries per page. Use a small number if you only need a few"},
            "cursor": text("Where to continue, taken from next_cursor of the previous page")});
        let change = json!({
            "id": text(&format!("Id of the {thing} to change")),
            "name": text("New name. It must be unique and have at most 120 characters"),
            "note": text("Internal note for colleagues, in Markdown. It replaces the previous note"),
            "tags": {"type": "array", "items": {"type": "string"}, "description": "Complete list of tags. Tags that are not in this list are removed"},
            "notify": {"type": "boolean", "description": "Whether to send a message to everyone who follows this entry"}});
        out.push(tool(&format!("search_{thing}s"), &format!("Search the {thing}s of the shop. Returns one page of entries with their id, name and state. Use the cursor to get further pages."), true, filter, &[]));
        out.push(tool(
            &format!("update_{thing}"),
            &format!("Change a {thing}. Only the fields that are given are changed. This cannot be undone."),
            false,
            change.clone(),
            &["id"],
        ));
        out.push(tool(
            &format!("archive_{thing}"),
            &format!("Archive a {thing}, so that it no longer appears in lists. Followers can be notified."),
            false,
            change,
            &["id"],
        ));
    }
    out
}
