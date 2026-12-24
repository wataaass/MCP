use super::*;

fn run(root: &Json) -> String {
    digest(root, "read_result", "r1", 9999)
}

#[test]
fn stays_within_budget_on_any_shape() {
    let deep = (0..60).fold("1".to_owned(), |v, i| format!(r#"{{"k{i}":{v},"s{i}":"{}"}}"#, "z ".repeat(99)));
    let wide: Vec<String> = (0..3000).map(|i| format!(r#""key{i}":[{i},"v{i}"]"#)).collect();
    let cells: Vec<String> = (0..900).map(|i| format!(r#"[{i},"name {i}",null,{}]"#, i % 2 == 0)).collect();
    let words: Vec<String> = (0..5000).map(|i| format!(r#""src/file{i}.rs""#)).collect();
    let mixed: Vec<String> =
        (0..900).map(|i| if i % 2 == 0 { i.to_string() } else { format!(r#"{{"a":{i}}}"#) }).collect();
    let fat: Vec<String> =
        (0..9).map(|i| format!(r#"{{"t{i}":"{}","id":{i}}}"#, "a|b\\n".repeat(3000))).collect();
    let docs = [
        deep,
        format!("{{{}}}", wide.join(",")),
        format!("[{}]", cells.join(",")),
        format!("[{}]", words.join(",")),
        format!("[{}]", mixed.join(",")),
        format!("[{}]", fat.join(",")),
        format!(r#"{{"content":"{}","sha":"abc"}}"#, "line of code\\n".repeat(9000)),
        "[]".into(),
        "{}".into(),
    ];
    for d in &docs {
        let out = run(&Json::parse(d).unwrap());
        let n = tokens::count(&out);
        assert!(n < BUDGET * 2, "{n} tokens for {}\n{out}", &d[..60.min(d.len())]);
    }
    assert!(run(&Json::parse(&docs[3]).unwrap()).contains("#|value\n0|src/file0.rs"));
    assert!(run(&Json::parse(&docs[2]).unwrap()).contains("1|1|name 1|false"));
    let file = run(&Json::parse(&docs[6]).unwrap());
    assert!(file.contains("sha=\"abc\"") && file.contains("$.content: text, 9000 lines"), "{file}");
}

#[test]
fn prefers_labels_over_nested_ids_and_keeps_paging_narrow() {
    let rows: Vec<String> = (0..200)
        .map(|i| {
            format!(
                r#"{{"id":{i},"title":"Title {i}","user":{{"login":"u{i}","id":9{i}}},"labels":[{{"name":"l{}"}}],
                "state":"open","url":"https://example.com/{i}","copy":"Title {i}"}}"#,
                i % 5
            )
        })
        .collect();
    let out = run(&Json::parse(&format!(r#"{{"n":200,"items":[{}]}}"#, rows.join(","))).unwrap());
    assert!(out.contains("\n#|id|title|user.login|labels[*].name\n0|0|Title 0|u0|[l0]\n"), "{out}");
    assert!(out.contains("$: n=200\n") && out.contains("Same in all rows: state=open\n"), "{out}");
    assert!(out.contains(r#""fields":["id","title","user.login","labels[*].name"],"offset":"#), "{out}");
}

#[test]
fn text_shows_both_ends_and_errors() {
    let log: Vec<String> = (0..5000)
        .map(|i| if i == 2500 { "ERROR disk full".into() } else { format!("line {i} ok") })
        .collect();
    let out = run(&Json::str(log.join("\n")));
    for want in ["$: text, 5000 lines", "\n0: line 0 ok", "\n2500: ERROR disk full", "\n4999: line 4999 ok"] {
        assert!(out.contains(want), "{want}\n{out}");
    }
}
