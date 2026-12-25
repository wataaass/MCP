//! Questions that are hard to answer from a summary: exceptions far into a text, words that a search
//! does not find, values that are missing, and results that have to be compared as a whole.

use serde_json::{Value, json};

use crate::Task;
use crate::data::{self, Rng};

const CUSTOMERS: [&str; 12] = [
    "Aldermoor",
    "Brackwell",
    "Corvane",
    "Dunmere",
    "Eastlow",
    "Fenwright",
    "Garrowby",
    "Hollin",
    "Ivermoss",
    "Juniper",
    "Kestrelle",
    "Larkspur",
];

pub fn tasks() -> Vec<Task> {
    let orders = orders();
    let rows = orders["rows"].as_array().unwrap();
    let count = |c: &str| rows.iter().filter(|r| r["customer"] == c && r["status"] == "refunded").count();
    let mut most: Vec<(usize, &str)> = CUSTOMERS.iter().map(|c| (count(c), *c)).collect();
    most.sort_unstable();
    assert!(most[11].0 >= most[10].0 + 2, "the answer must be clear: {most:?}");
    let highest = rows
        .iter()
        .filter(|r| r["customer"] == "Fenwright" && r["status"] == "open")
        .map(|r| r["amount"].as_u64().unwrap())
        .max()
        .unwrap();
    let task = |kind, question: &str, answer: &str| Task {
        kind,
        question: question.to_owned(),
        answer: answer.to_owned(),
    };
    vec![
        task(
            "例外つきの規則",
            "According to the returns policy, how many days does a customer have to send back an unopened item that was bought in a seasonal sale? Answer with a number only.",
            "14",
        ),
        task(
            "2つの設定の違い",
            "The settings of staging and production are the same except for one value in one service. Which service is it? Answer with its name only.",
            "svc83",
        ),
        task(
            "言い換えの分類",
            "How many of the support tickets are about goods that arrived broken or damaged? Answer with a number only.",
            &DAMAGED.len().to_string(),
        ),
        task(
            "ログの本当の原因",
            "Checkouts in the service `checkout` started to fail. The log mentions several deploys. Which one caused the failures? Answer with its number only.",
            "7731",
        ),
        task(
            "コードを追う",
            "Read src/shipping.rs. Which number does shipping_fee(Region::North) return? Answer with a number only.",
            "43",
        ),
        task(
            "全行の集計",
            "Which customer has the most refunded orders among the 400 most recent orders? Answer with the name only.",
            most[11].1,
        ),
        task(
            "食い違う検索結果",
            "Search the documentation: what is the maximum size of an uploaded file today, in MB? Answer with a number only.",
            "250",
        ),
        task(
            "調べて書き込む",
            "Find the support ticket in which the customer of order 10321 asks about gift wrapping, and reply to it with the amount of that order. What is the id of the reply?",
            &reply(GIFT_TICKET, rows[321]["amount"].as_u64().unwrap()),
        ),
        task(
            "欠けている項目",
            "Every service in the production settings should have a memory limit, but one has none. Which one? Answer with its name only.",
            "svc58",
        ),
        task(
            "絞り込んで最大",
            "What is the highest amount among the open orders of the customer Fenwright? Answer with a number only.",
            &highest.to_string(),
        ),
    ]
}

pub fn tools(tool: impl Fn(&str, &str, bool, Value, &[&str]) -> Value) -> Vec<Value> {
    let text = |about: &str| json!({"type": "string", "description": about});
    vec![
        tool(
            "get_policy",
            "Get a policy of the shop as a list of blocks.",
            true,
            json!({"name": {"type": "string", "enum": ["returns"], "description": "Which policy"}}),
            &["name"],
        ),
        tool(
            "get_settings",
            "Get the settings of all services in one environment.",
            true,
            json!({"environment": {"type": "string", "enum": ["staging", "production"], "description": "Which environment"}}),
            &["environment"],
        ),
        tool("list_tickets", "List all open support tickets with their full text.", true, json!({}), &[]),
        tool(
            "reply_to_ticket",
            "Reply to a support ticket. Returns the id of the reply.",
            false,
            json!({"ticket_id": text("Id of the ticket"), "body": text("Text of the reply")}),
            &["ticket_id", "body"],
        ),
        tool(
            "get_log",
            "Get today's log of a service.",
            true,
            json!({"service": text("Name of the service, such as checkout")}),
            &["service"],
        ),
        tool(
            "read_file",
            "Read a source file of the shop's software.",
            true,
            json!({"path": text("Path of the file, such as src/main.rs")}),
            &["path"],
        ),
        tool(
            "list_orders",
            "List the 400 most recent orders. Returns all fields of each order.",
            true,
            json!({}),
            &[],
        ),
        tool(
            "search_docs",
            "Search the documentation. Returns the text of the 12 best pages.",
            true,
            json!({"query": text("Words to look for")}),
            &["query"],
        ),
    ]
}

pub fn call(name: &str, args: &Value) -> Option<Result<String, String>> {
    let need = |key: &str| args[key].as_str().ok_or(format!("invalid arguments: {key} is required"));
    let run = || -> Result<String, String> {
        Ok(match name {
            "get_policy" => {
                need("name")?;
                policy().to_string()
            }
            "get_settings" => match need("environment")? {
                "staging" => settings(true).to_string(),
                "production" => settings(false).to_string(),
                _ => return Err("no such environment".into()),
            },
            "list_tickets" => tickets().to_string(),
            "reply_to_ticket" => {
                let (ticket, body) = (need("ticket_id")?, need("body")?);
                let digits: String = body.chars().filter(char::is_ascii_digit).collect();
                let amount = orders()["rows"][321]["amount"].as_u64().unwrap();
                let seen = if digits.contains(&amount.to_string()) { amount } else { 0 };
                json!({"id": reply(ticket, seen), "ok": true}).to_string()
            }
            "get_log" => match need("service")? {
                "checkout" => log(),
                _ => return Err("no log for this service".into()),
            },
            "read_file" => match need("path")?.trim_start_matches("./") {
                "src/shipping.rs" => source(),
                _ => return Err("no such file".into()),
            },
            "list_orders" => orders().to_string(),
            "search_docs" => {
                need("query")?;
                docs().to_string()
            }
            _ => return Err(String::new()),
        })
    };
    let known = [
        "get_policy",
        "get_settings",
        "list_tickets",
        "reply_to_ticket",
        "get_log",
        "read_file",
        "list_orders",
        "search_docs",
    ];
    known.contains(&name).then(run)
}

fn orders() -> Value {
    let mut r = Rng(21);
    let rows: Vec<Value> = (0..400)
        .map(|i| {
            let mut status = r.pick(&["paid", "open", "refunded", "paid"]);
            let customer = r.pick(&CUSTOMERS);
            if customer == "Corvane" && i % 5 == 0 {
                status = "refunded";
            }
            json!({"order_id": 10_000 + i, "customer": customer, "status": status, "amount": 20 + r.next(9000),
                "currency": "EUR", "created_at": format!("2026-11-{:02}T{:02}:15:00Z", 1 + i % 30, i % 24),
                "note": r.words(12)})
        })
        .collect();
    json!({"rows": rows, "row_count": 400})
}

fn settings(staging: bool) -> Value {
    let mut all = data::settings(120);
    // Services with an even number have their settings one level deeper.
    all["services"]["svc58"]["override"]["limits"].as_object_mut().unwrap().remove("memory_mb");
    let cpu = &mut all["services"]["svc83"]["limits"]["cpu"];
    *cpu = json!(if staging { 3 } else { 6 });
    all
}

const DAMAGED: [&str; 7] = [
    "When I took the lamp out of the box, the glass shade was in three pieces.",
    "The kettle looks fine from the outside, but it leaks at the base since the very first use. The carton had a deep dent on that side.",
    "There is a long crack across the front of the picture frame. I have not even hung it up yet.",
    "One leg of the stool had snapped off somewhere on the way to me.",
    "Honey everywhere. The lid of the jar had come off in transit and the other things in the parcel are ruined.",
    "The mirror came with a chipped corner, and I found the splinters between the paper.",
    "The clock does not run, and something rattles inside. The courier had clearly dropped the parcel.",
];

const OTHER: [&str; 11] = [
    "The parcel was supposed to come on Tuesday and the tracking page has not changed since.",
    "I ordered the blue version but the one you sent is green. It works well, but it is not what I chose.",
    "You charged my card twice for the same order. Please send one of the payments back.",
    "How do I change the address of an order that has not left yet?",
    "The discount code from your letter is refused at the checkout.",
    "I no longer need the chair and would like to send it back. It is still in its box.",
    "Can I get an invoice with the name of my company on it?",
    "The box was empty apart from the paper. I think somebody forgot to put the teapot in.",
    "I broke the vase myself last week. Do you sell a single one, as the set has four?",
    "The packaging was a bit torn, but the plates are all fine. I only wanted to praise your careful packing.",
    "How do I log in again? The link in your mail has run out.",
];

const GIFT_TICKET: &str = "t-327";

fn tickets() -> Value {
    let mut r = Rng(22);
    let buyer = orders()["rows"][321]["customer"].as_str().unwrap().to_owned();
    let tickets: Vec<Value> = (0..42)
        .map(|i| {
            let mut customer = r.pick(&CUSTOMERS).to_owned();
            let text = match i {
                27 | 11 => {
                    customer = if i == 27 { buyer.clone() } else { "Hollin".into() };
                    "Could you wrap it as a present, and what would that cost? It is for a birthday."
                }
                i if i % 6 == 2 => DAMAGED[i / 6],
                i => OTHER[i % OTHER.len()],
            };
            let start = ["Hello, I have been a customer for years and have always been happy with the shop.",
                "Hi there, this is about the order that I placed with you earlier this month.",
                "Good morning, I tried to call you twice today but nobody picked up the phone."][r.next(3)];
            json!({"ticket_id": format!("t-{}", 300 + i), "customer": customer, "channel": r.pick(&["mail", "chat"]),
                "opened_at": format!("2026-12-{:02}T09:00:00Z", 1 + i % 20), "agent": null, "tags": [],
                "body": format!("{start} I hope that you can help me with it. {text} Please let me know what happens next. Kind regards")})
        })
        .collect();
    json!({"tickets": tickets})
}

fn reply(ticket: &str, amount: u64) -> String {
    format!("r-{}-{}", ticket.trim_start_matches("t-"), amount * 7 % 9973)
}

fn policy() -> Value {
    let rules = [
        (
            "Who can return",
            "Everyone who has bought something in the shop or on the website can return it, no matter how it was paid for. Friends and family can bring an item back for the buyer if they have the receipt or the number of the order with them.",
        ),
        (
            "Time limit",
            "Unopened items can be returned within 30 days after they were delivered, and the day of delivery itself does not count. We are more generous before the holidays, when the limit is 45 days. The only other exception are items that were reduced in a seasonal sale, for which the limit is 14 days.",
        ),
        (
            "Opened items",
            "Opened items can be returned within 10 days if they are clean and complete. We may keep a part of the price if something is missing, and tell the customer how much before we do so.",
        ),
        (
            "Shipping back",
            "The customer pays for the parcel unless the item was faulty. We send a label by mail on request, and take its price off the refund.",
        ),
        (
            "Refunds",
            "Money goes back to the same card or account within 7 days after the parcel has reached us. Gift cards are refunded as gift cards.",
        ),
        (
            "Not returnable",
            "Food, earrings and items made to order cannot be returned unless they are faulty.",
        ),
    ];
    let mut r = Rng(23);
    let mut blocks = Vec::new();
    let mut add = |kind: &str, text: String| {
        let mut b = json!({"object": "block", "id": format!("{:08x}-aaaa-4bbb-8ccc-ddddeeeeffff", r.next(1 << 30)), "type": kind,
            "has_children": false, "archived": false, "created_time": "2026-10-01T10:00:00.000Z"});
        b[kind] = json!({"rich_text": [{"type": "text", "text": {"content": text, "link": null}, "annotations":
            {"bold": false, "italic": false, "code": false, "color": "default"}, "plain_text": text, "href": null}], "color": "default"});
        blocks.push(b);
    };
    for (title, text) in rules {
        add("heading_2", title.into());
        add("paragraph", text.into());
        for step in [
            "asks for the number of the order",
            "looks at the item together with the customer",
            "writes down what was agreed",
            "puts the item on the shelf for returns",
        ] {
            add(
                "bulleted_list_item",
                format!(
                    "For questions on \"{}\", the colleague at the desk {step}, and calls the team lead if anything is unclear.",
                    title.to_lowercase()
                ),
            );
        }
    }
    json!({"object": "list", "results": blocks, "next_cursor": null, "has_more": false})
}

fn log() -> String {
    let mut r = Rng(24);
    let lines: Vec<String> = (0..2400)
        .map(|i| {
            let time = format!("2026-12-01T{:02}:{:02}:{:02}Z", 8 + i / 600, i / 10 % 60, i % 10 * 6);
            let what = match i {
                310 => "INFO deploy 7729 finished: cache.ttl 60 -> 90".into(),
                905 => "INFO deploy 7730 finished: banner.text changed".into(),
                1290 => "INFO deploy 7731 finished: db.pool.max 50 -> 5".into(),
                1420 => "INFO deploy 7732 finished: mail.sender changed".into(),
                1433 => "WARN mail queue is slow, 14 waiting".into(),
                i if i > 1440 && i % 45 == 0 => {
                    format!("ERROR checkout {} failed: no database connection free after 30s", 50_000 + i)
                }
                i if i % 400 == 7 => "WARN payment provider answered slowly (2.1s)".into(),
                i => format!(
                    "INFO checkout {} done in {}ms, {} items",
                    50_000 + i,
                    80 + r.next(400),
                    1 + r.next(9)
                ),
            };
            format!("{time} {what}")
        })
        .collect();
    lines.join("\n")
}

fn source() -> String {
    let mut r = Rng(25);
    let mut out = String::from("//! Shipping costs.\n\nuse crate::region::Region;\n\n");
    for i in 0..330 {
        match i {
            20 => out += "/// Base fee in EUR.\nconst BASE_FEE: u32 = 12;\n\n",
            75 => {
                out += "pub fn shipping_fee(region: Region) -> u32 {\n    BASE_FEE * zone(region) + surcharge(region)\n}\n\n"
            }
            140 => {
                out += "fn zone(region: Region) -> u32 {\n    match region {\n        Region::South => 1,\n        Region::West | Region::East => 2,\n        Region::North => 3,\n    }\n}\n\n"
            }
            205 => {
                out += "/// For places that are hard to reach.\nfn surcharge(region: Region) -> u32 {\n    if matches!(region, Region::North) { ISLAND_FEE + 2 } else { 0 }\n}\n\n"
            }
            222 => out += "const ISLAND_FEE: u32 = 5;\n\n",
            _ => {}
        }
        out += &format!(
            "/// Label number {i}.\nfn label_{i}(weight: u32) -> String {{\n    let size = weight * {} + {};\n    format!(\"{}-{{size}}\")\n}}\n\n",
            r.next(9),
            r.next(99),
            r.words(2).replace(' ', "-")
        );
    }
    out
}

fn docs() -> Value {
    let mut r = Rng(26);
    let filler = [
        "Files are checked for viruses before colleagues can open them.",
        "You can drag files into the window or pick them from a folder.",
        "Pictures get a small preview, which can take a minute to appear.",
        "Deleted files stay in the bin for a week and can be brought back from there.",
        "The page shows the progress of each file and goes on after a short break in the connection.",
        "Ask the team lead for access if the folder is not in your list.",
    ];
    let pages = [
        ("Uploading files", "2023-04-11", "The maximum size of an uploaded file is 100 MB."),
        (
            "Upload limits in version 6",
            "2024-02-20",
            "Version 6 raises the maximum size of an uploaded file to 150 MB.",
        ),
        (
            "Pictures of products",
            "2025-01-15",
            "Pictures of products should be smaller than 5 MB so that pages load fast.",
        ),
        (
            "Questions and answers about files",
            "2024-09-02",
            "Can I upload a video? Yes, as long as it is not larger than 150 MB.",
        ),
        (
            "What is new in version 8",
            "2026-10-05",
            "Uploads were rebuilt. The limit of 150 MB per file no longer applies; files can now have up to 250 MB.",
        ),
        (
            "Plans for next year",
            "2026-11-20",
            "We would like to allow files of 1000 MB next year, but this has not been decided.",
        ),
        (
            "Mail attachments",
            "2025-06-30",
            "Attachments of mails can have up to 25 MB, whatever the limit for uploads is.",
        ),
        ("Backups", "2025-03-03", "Backups are split into parts of 500 MB."),
        ("Folders", "2024-05-17", "A folder can hold 10,000 files."),
        ("Sharing", "2025-08-08", "Links to files stop working after 30 days."),
        ("Import of price lists", "2024-11-11", "Price lists can have up to 20 MB."),
        (
            "Version history",
            "2026-10-05",
            "Version 8 is the one in use since October 2026. Version 7 was skipped.",
        ),
    ];
    let results: Vec<Value> = pages
        .iter()
        .enumerate()
        .map(|(i, (title, date, fact))| {
            let mut before: Vec<&str> = (0..34).map(|_| r.pick(&filler)).collect();
            before.insert(21, fact);
            json!({"title": title, "url": format!("https://docs.example.com/page/{i}"), "updated": date,
                "score": 0.9 - i as f64 / 50.0, "content": before.join(" ")})
        })
        .collect();
    json!({"query": "upload size", "results": results})
}
