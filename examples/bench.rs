//! Offline benchmark: replays made-up tool results through the real filter and plays scripted
//! follow-up reads. No model is involved, so it measures size, not whether a model succeeds.
//!
//! `cargo run --release --example bench` prints docs/BENCHMARK.md; `-- --check` compares it.

use resultlens::config::Config;
use resultlens::proxy::filter::{Filter, FromClient};
use resultlens::tokens;
use serde_json::{Value, json};

/// Assumed conversation size and remaining turns for the cost column.
const CONTEXT: f64 = 60_000.0;
const TURNS: f64 = 2.0;

enum Read {
    /// One call with these arguments.
    One(Value),
    /// The same, then every `next:` until the end.
    All(Value),
}

struct Case {
    name: &'static str,
    need: &'static str,
    data: String,
    reads: Vec<Read>,
    /// Text that must appear in what the model was sent.
    facts: Vec<String>,
}

struct Row {
    name: &'static str,
    need: &'static str,
    raw: usize,
    first: usize,
    total: usize,
    calls: usize,
    cost: f64,
}

fn main() {
    let rows: Vec<Row> = cases().into_iter().map(run).collect();
    let report = report(&rows);
    if std::env::args().any(|a| a == "--check") {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/docs/BENCHMARK.md");
        let saved = std::fs::read_to_string(path).expect("docs/BENCHMARK.md exists").replace("\r\n", "\n");
        assert!(saved == report, "docs/BENCHMARK.md is stale; regenerate it.\n{report}");
        println!("ok: {} cases", rows.len());
    } else {
        print!("{report}");
    }
}

fn run(case: Case) -> Row {
    let mut filter = Filter::new("demo", Config::default());
    let call = |tool: &str, args: &Value| {
        json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": tool, "arguments": args}})
            .to_string()
    };
    let text = |line: &str| {
        let v: Value = serde_json::from_str(line).unwrap();
        assert_ne!(v["result"]["isError"], true, "{}: {line}", case.name);
        v["result"]["content"][0]["text"].as_str().unwrap().to_owned()
    };
    assert!(matches!(filter.from_client(call("tool", &json!({})).as_bytes()), FromClient::Forward));
    let reply =
        json!({"jsonrpc": "2.0", "id": 1, "result": {"content": [{"type": "text", "text": case.data}]}});
    let first = filter.from_server(&reply.to_string()).map_or_else(|| case.data.clone(), |l| text(&l));

    // Ids are random per run; a fixed one keeps the report reproducible.
    let id = first.split("id \"").nth(1).and_then(|s| s.split('"').next()).unwrap_or("none").to_owned();
    let count = |s: &str| tokens::count(&s.replace(&id, "demo-abc1"));

    let raw = tokens::count(&case.data);
    let mut seen = first.clone();
    let mut total = count(&first);
    let mut calls = 0;
    let mut spoken = 0;
    for read in &case.reads {
        let (mut args, all) = match read {
            Read::One(a) => (a.clone(), false),
            Read::All(a) => (a.clone(), true),
        };
        args["id"] = json!(id);
        loop {
            let FromClient::Reply(line) = filter.from_client(call("read_result", &args).as_bytes()) else {
                panic!("read_result was forwarded")
            };
            let answer = text(&line);
            calls += 1;
            spoken += count(&args.to_string()) + 30;
            total += count(&answer);
            seen += &answer;
            match answer.split_once("\nnext: read_result(") {
                Some((_, next)) if all => {
                    args = serde_json::from_str(next.strip_suffix(')').unwrap()).unwrap();
                }
                _ => break,
            }
        }
    }
    for f in &case.facts {
        assert!(seen.contains(f.as_str()), "{}: the model never saw {f:?}", case.name);
    }
    // Prices relative to one input token: cache write 1.25, cache read 0.1, output 5.
    let keep = 1.25 + 0.1 * TURNS;
    let direct = raw as f64 * keep;
    let ours = total as f64 * keep + calls as f64 * 0.1 * CONTEXT + spoken as f64 * (5.0 + keep);
    let cost = 1.0 - ours / direct;
    Row { name: case.name, need: case.need, raw, first: count(&first), total: total + spoken, calls, cost }
}

fn report(rows: &[Row]) -> String {
    let pct = |x: f64| {
        let n = (x * -100.0).round();
        if n == 0.0 { "0%".to_owned() } else { format!("{n:+}%") }
    };
    let mut out = String::from(HEAD);
    for r in rows {
        out += &format!(
            "| {} | {} | {} | {} | {} | {} | {} | {} |\n",
            r.name,
            r.need,
            r.raw,
            r.first,
            r.calls,
            r.total,
            pct(1.0 - r.total as f64 / r.raw as f64),
            pct(r.cost)
        );
    }
    out + TAIL
}

const HEAD: &str = "\
# ベンチマーク（段1・2: 再生と台本）

`cargo run --release --example bench > docs/BENCHMARK.md` で作り直す。CI が、この表が最新かどうかと、
必要な情報が AI に渡ったかどうかを毎回確かめる。

| データ | 必要な情報 | 元 | 最初の応答 | 追加取得 | 合計 | トークン | 費用の試算 |
|---|---|---:|---:|---:|---:|---:|---:|
";

const TAIL: &str = "
読み方:

- 数字は `o200k_base` での推定トークン。「合計」は最初の応答、追加取得の応答、呼び出し文を足したもの。
- 「費用の試算」は、追加取得のたびに会話全体（60,000 トークンと仮定）をキャッシュから読み直す分も含む。
  単価は入力を1として、キャッシュ書き込み 1.25、読み込み 0.1、出力 5。残りは2ターンと仮定した。
- プラスは、圧縮したせいで**増えた**ことを示す。全文や全行が必要な場面では損をする。
- データは架空。追加取得は、必要な引数を最初から正しく選べた場合の台本で、AI は動かしていない。
  実際の AI がこのとおりに読むか、正しく答えられるかは、この表からは分からない（段3で測る）。
- 比べる相手は「出力をそのまま受け取る場合」。大きな出力をファイルに退避するクライアントでは、差は小さくなる。
";

/// Small deterministic generator, so that fixtures never change between runs.
struct Rng(u64);

impl Rng {
    fn next(&mut self, n: usize) -> usize {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) as usize % n
    }

    fn pick<'a>(&mut self, of: &[&'a str]) -> &'a str {
        of[self.next(of.len())]
    }

    fn words(&mut self, n: usize) -> String {
        const WORDS: [&str; 24] = [
            "cache", "request", "server", "when", "the", "update", "fails", "after", "config", "user", "and",
            "retry", "with", "empty", "result", "page", "timeout", "should", "return", "large", "file",
            "missing", "on", "index",
        ];
        (0..n).map(|_| self.pick(&WORDS)).collect::<Vec<_>>().join(" ")
    }
}

fn person(r: &mut Rng) -> Value {
    let login = format!("{}-{}", r.pick(&["aki", "bo", "cam", "dee", "eli"]), r.next(90) + 10);
    let api = format!("https://api.example.com/users/{login}");
    json!({"login": login, "id": r.next(9_999_999), "node_id": format!("U_{:012x}", r.next(1 << 30)),
        "avatar_url": format!("https://img.example.com/u/{}?v=4", r.next(9_999_999)), "url": api,
        "html_url": format!("https://example.com/{login}"), "followers_url": format!("{api}/followers"),
        "following_url": format!("{api}/following{{/other_user}}"), "gists_url": format!("{api}/gists{{/gist_id}}"),
        "starred_url": format!("{api}/starred{{/owner}}{{/repo}}"), "repos_url": format!("{api}/repos"),
        "events_url": format!("{api}/events{{/privacy}}"), "type": "User", "site_admin": false})
}

fn issues(n: usize) -> Value {
    let mut r = Rng(1);
    let items: Vec<Value> = (0..n)
        .map(|i| {
            let api = format!("https://api.example.com/repos/acme/shop/issues/{}", 900 - i);
            let labels: Vec<Value> = (0..r.next(3))
                .map(|_| {
                    let name = r.pick(&["bug", "docs", "perf", "urgent", "question"]);
                    json!({"id": r.next(99999), "name": name, "color": "d73a4a", "default": false,
                        "url": format!("https://api.example.com/repos/acme/shop/labels/{name}")})
                })
                .collect();
            json!({"id": 3_000_000_000_u64 + r.next(99_999_999) as u64, "number": 900 - i,
                "node_id": format!("I_{:012x}", r.next(1 << 30)), "url": api,
                "labels_url": format!("{api}/labels{{/name}}"), "comments_url": format!("{api}/comments"),
                "events_url": format!("{api}/events"), "html_url": format!("https://example.com/acme/shop/issues/{}", 900 - i),
                "title": r.words(6), "user": person(&mut r), "labels": labels, "state": "open", "locked": false,
                "assignee": if r.next(2) == 0 { person(&mut r) } else { Value::Null }, "milestone": null,
                "comments": r.next(20), "created_at": format!("2026-0{}-1{}T08:00:00Z", r.next(9) + 1, r.next(10)),
                "updated_at": format!("2026-1{}-1{}T09:30:00Z", r.next(3), r.next(10)), "closed_at": null,
                "author_association": r.pick(&["NONE", "MEMBER"]), "active_lock_reason": null,
                "body": r.words(120),
                "reactions": {"url": format!("{api}/reactions"), "total_count": 0, "+1": 0, "-1": 0, "laugh": 0}})
        })
        .collect();
    json!({"total_count": n, "incomplete_results": false, "items": items})
}

fn orders(n: usize) -> Value {
    let mut r = Rng(2);
    let rows: Vec<Value> = (0..n)
        .map(|i| {
            json!({"order_id": 10_000 + i, "customer_name": person(&mut r)["login"], "status": r.pick(&["paid", "open", "refunded"]),
                "amount": r.next(90_000) as f64 / 100.0, "currency": "EUR",
                "created_at": format!("2026-11-{:02}T{:02}:00:00Z", r.next(28) + 1, r.next(24)),
                "warehouse": r.pick(&["north", "south"]), "internal_note": r.words(10)})
        })
        .collect();
    json!({"rows": rows, "row_count": n})
}

fn blocks(n: usize) -> Value {
    let mut r = Rng(3);
    let results: Vec<Value> = (0..n)
        .map(|i| {
            let kind = if i % 8 == 0 { "heading_2" } else { "paragraph" };
            let content = r.words(if i % 8 == 0 { 4 } else { 14 });
            let by = json!({"object": "user", "id": format!("{:08x}-1111-4222-8333-444455556666", r.next(1 << 30))});
            let mut b = json!({"object": "block", "id": format!("{:08x}-aaaa-4bbb-8ccc-ddddeeeeffff", r.next(1 << 30)),
                "parent": {"type": "page_id", "page_id": "0f0f0f0f-1234-4123-8123-abcdefabcdef"},
                "created_time": "2026-10-01T10:00:00.000Z", "last_edited_time": "2026-10-02T10:00:00.000Z",
                "created_by": by, "last_edited_by": by, "has_children": false, "archived": false, "in_trash": false,
                "type": kind});
            b[kind] = json!({"rich_text": [{"type": "text", "text": {"content": content, "link": null},
                "annotations": {"bold": false, "italic": false, "strikethrough": false, "underline": false,
                    "code": false, "color": "default"},
                "plain_text": content, "href": null}], "color": "default"});
            b
        })
        .collect();
    json!({"object": "list", "results": results, "next_cursor": null, "has_more": false})
}

fn log(n: usize) -> String {
    let mut r = Rng(4);
    let lines: Vec<String> = (0..n)
        .map(|i| match i {
            1800 => "2026-12-01T10:30:00Z ERROR migration 0042 failed: column \"region\" already exists"
                .to_owned(),
            _ => format!("2026-12-01T10:{:02}:{:02}Z INFO {}", i / 60 % 60, i % 60, r.words(9)),
        })
        .collect();
    lines.join("\n")
}

fn settings() -> Value {
    let mut r = Rng(5);
    let mut services = serde_json::Map::new();
    for i in 0..120 {
        let mut s = json!({"image": format!("registry.example.com/{}:{}", r.pick(&["web", "api", "job"]), r.next(90)),
            "env": {"LOG_LEVEL": r.pick(&["info", "debug"]), "POOL": r.next(50)}, "ports": [8000 + i],
            "limits": {"cpu": r.next(8), "memory_mb": 256 * (1 + r.next(8))}, "notes": r.words(25)});
        if i % 2 == 0 {
            s = json!({"extends": "base", "override": s});
        }
        services.insert(format!("svc{i}"), s);
    }
    services["svc31"]["env"]["PAYMENT_TIMEOUT"] = json!("45s");
    json!({"version": 3, "region": "eu-west", "services": services})
}

fn cases() -> Vec<Case> {
    let list = issues(30);
    let items = list["items"].as_array().unwrap();
    let get = |i: usize, p: &str| items[i].pointer(p).unwrap().as_str().unwrap().to_owned();
    let table = orders(400);
    let page = blocks(60);
    let config = settings();
    let source = |n| {
        let mut r = Rng(6);
        (0..n)
            .map(|i| format!("    let value_{i} = compute({}, \"{}\");", r.next(999), r.words(4)))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let long = source(1000);
    let last = long.lines().last().unwrap().trim().to_owned();
    let assigned: Vec<String> =
        (0..30).filter(|&i| !items[i]["assignee"].is_null()).map(|i| get(i, "/assignee/login")).collect();
    let amounts: Vec<String> =
        table["rows"].as_array().unwrap().iter().map(|r| format!("|{}", r["amount"])).collect();
    let texts: Vec<String> = page["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b[b["type"].as_str().unwrap()]["rich_text"][0]["plain_text"].as_str().unwrap().to_owned())
        .collect();
    vec![
        Case {
            name: "Issue 一覧 30件",
            need: "番号・題名・ラベル",
            data: list.to_string(),
            reads: vec![],
            facts: (0..10).map(|i| get(i, "/title")).collect(),
        },
        Case {
            name: "Issue 一覧 30件",
            need: "1件の本文",
            data: list.to_string(),
            reads: vec![Read::One(json!({"path": "$.items[7].body"}))],
            facts: vec![get(7, "/body")],
        },
        Case {
            name: "Issue 一覧 30件",
            need: "全件の担当者",
            data: list.to_string(),
            reads: vec![Read::All(json!({"path": "$.items", "fields": ["number", "assignee.login"]}))],
            facts: assigned,
        },
        Case {
            name: "Issue 一覧 30件",
            need: "全件の全項目",
            data: list.to_string(),
            reads: vec![Read::All(json!({"path": "$.items"}))],
            facts: (0..30).map(|i| get(i, "/body")).collect(),
        },
        Case {
            name: "DB の行 400件",
            need: "特定の1件",
            data: table.to_string(),
            reads: vec![Read::One(json!({"path": "$.rows", "search": "\"order_id\":10321"}))],
            facts: vec![table["rows"][321]["internal_note"].as_str().unwrap().to_owned()],
        },
        Case {
            name: "DB の行 400件",
            need: "全行の金額（合計用）",
            data: table.to_string(),
            reads: vec![Read::All(json!({"path": "$.rows", "fields": ["amount"]}))],
            facts: amounts,
        },
        Case {
            name: "文書のブロック 60件",
            need: "全文",
            data: page.to_string(),
            reads: vec![Read::All(
                json!({"path": "$.results", "fields": ["heading_2.rich_text[*].plain_text", "paragraph.rich_text[*].plain_text"]}),
            )],
            facts: texts,
        },
        Case {
            name: "ログ 3000行",
            need: "失敗の原因",
            data: log(3000),
            reads: vec![],
            facts: vec!["migration 0042 failed: column \"region\" already exists".into()],
        },
        Case {
            name: "不規則な設定 JSON",
            need: "1つの設定値",
            data: config.to_string(),
            reads: vec![Read::One(json!({"search": "PAYMENT_TIMEOUT"}))],
            facts: vec!["45s".into()],
        },
        Case {
            name: "ソースコード 250行",
            need: "全文",
            data: source(250),
            reads: vec![],
            facts: vec!["value_249".into()],
        },
        Case {
            name: "ソースコード 1000行",
            need: "全文",
            data: long.clone(),
            reads: vec![Read::All(json!({}))],
            facts: vec![last],
        },
        Case {
            name: "小さな一覧 3件",
            need: "すべて",
            data: issues(3).to_string(),
            reads: vec![],
            facts: vec![],
        },
    ]
}
