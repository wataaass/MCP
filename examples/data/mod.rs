//! Made-up tool results, shared by the benchmarks.

use serde_json::{Value, json};

/// Small deterministic generator, so that fixtures never change between runs.
pub struct Rng(pub u64);

impl Rng {
    pub fn next(&mut self, n: usize) -> usize {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) as usize % n
    }

    pub fn pick<'a>(&mut self, of: &[&'a str]) -> &'a str {
        of[self.next(of.len())]
    }

    pub fn words(&mut self, n: usize) -> String {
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

pub fn issues(n: usize) -> Value {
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

pub fn orders(n: usize) -> Value {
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

pub fn blocks(n: usize) -> Value {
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

pub fn log(n: usize) -> String {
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

pub fn settings(n: usize) -> Value {
    let mut r = Rng(5);
    let mut services = serde_json::Map::new();
    for i in 0..n {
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
