//! Drives `import` and `undo` with a home folder made for the test.

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;

use common::{Server, Session, TempDir, fake};
use serde_json::{Value, json};

struct Home(TempDir);

impl Home {
    fn new(name: &str) -> Home {
        let home = Home(TempDir::new(name));
        let bin = home.path("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::copy(fake(), bin.join(format!("claude{}", std::env::consts::EXE_SUFFIX))).unwrap();
        home
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.0.join(name)
    }

    fn write(&self, name: &str, text: &str) -> PathBuf {
        let path = self.path(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        path
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = self.0.proxy(args);
        for var in ["HOME", "USERPROFILE", "CLAUDE_CONFIG_DIR"] {
            cmd.env(var, &self.0.0);
        }
        cmd.env("APPDATA", self.path("roaming")).env("LOCALAPPDATA", self.path("local"));
        cmd.env("PATH", self.path("bin")).env("NO_PROXY", "127.0.0.1");
        for var in ["CLAUDECODE", "CLINE_MCP_SETTINGS_PATH", "CLINE_DATA_DIR", "CLINE_DIR"] {
            cmd.env_remove(var);
        }
        cmd
    }

    fn run(&self, args: &[&str]) -> (bool, String) {
        output(&mut self.command(args))
    }
}

fn output(cmd: &mut Command) -> (bool, String) {
    let out = cmd.output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
    assert!(!text.contains("hunter2"), "secrets must not be shown: {text}");
    (out.status.success(), text)
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap()
}

fn parse(path: &Path) -> Value {
    serde_json::from_str(&read(path)).unwrap()
}

/// Starts a server the way a client would.
fn start(home: &Home, entry: &Value) -> Session {
    let mut cmd = home.command(&[]);
    assert_eq!(entry["command"], cmd.get_program().to_str().unwrap());
    cmd.args(entry["args"].as_array().unwrap().iter().map(|a| a.as_str().unwrap()));
    for (k, v) in entry["env"].as_object().into_iter().flatten() {
        cmd.env(k, v.as_str().unwrap());
    }
    Session::start(cmd, "2025-11-25")
}

fn desktop() -> &'static str {
    if cfg!(target_os = "macos") {
        "Library/Application Support/Claude/claude_desktop_config.json"
    } else if cfg!(windows) {
        "local/Claude-Data/claude_x/claude_desktop_config.json"
    } else {
        // `TempDir::proxy` sets XDG_CONFIG_HOME to the folder itself.
        "Claude/claude_desktop_config.json"
    }
}

#[test]
fn three_clients_there_and_back() {
    let home = Home::new("import");
    let (server, locked) = (Server::start(Some("hunter2")), Server::start(Some("other")));
    let fake = json!(fake()).to_string();
    let desktop = home.write(
        desktop(),
        &format!("{{\n    \"theme\": \"dark\", \"big\": 12345678901234567890123,\n    \"mcpServers\": {{\"one\": {{\"command\": {fake}, \"args\": [ ]}}}}\n}}\n"),
    );
    let grok = home.write(
        ".cursor/mcp.json",
        &format!(
            r#"{{"mcpServers": {{
              "far": {{"url": "{}", "headers": {{"Authorization": "Bearer hunter2"}}}},
              "locked": {{"url": "{}"}},
              "old": {{"type": "sse", "url": "https://example.com/sse"}}}}}}"#,
            server.url(),
            locked.url()
        ),
    );
    let project = home.path("project");
    std::fs::create_dir_all(&project).unwrap();
    let project = project.to_str().unwrap();
    let before = json!({"oauthAccount": {"kept": true},
        "mcpServers": {"two": {"type": "stdio", "command": fake, "args": ["a b"], "env": {"K": "hunter2"}},
                       "odd": {"command": "x", "cwd": "/tmp"}},
        "projects": {project: {"mcpServers": {"three": {"command": "npx"}}},
                     "/no/such/folder": {"mcpServers": {"four": {"command": "npx"}}}}});
    let code = home.write(".claude.json", &before.to_string());
    let old = [read(&desktop), read(&grok)];

    let (ok, plan) = home.run(&["import"]);
    assert!(ok && plan.contains("--apply"), "{plan}");
    assert!([read(&desktop), read(&grok)] == old && parse(&code) == before, "nothing may change yet");

    let (ok, done) = home.run(&["import", "--apply"]);
    assert!(ok, "{done}");
    for name in ["one", "far", "two", "three"] {
        assert!(plan.contains(&format!("+ {name}: would be wrapped")), "{plan}");
        assert!(done.contains(&format!("+ {name}: wrapped")), "{done}");
    }
    for skipped in [
        "locked: skipped, it needs a login",
        "old: skipped, it uses the \"sse\"",
        "odd: skipped",
        "four: skipped",
    ] {
        assert!(done.contains(skipped), "{done}");
    }
    let entries = [&parse(&desktop)["mcpServers"]["one"], &parse(&grok)["mcpServers"]["far"]];
    for entry in entries {
        assert!(!entry["args"].to_string().contains("hunter2"), "{entry}");
        let mut s = start(&home, entry);
        s.raw("tools/list", json!({}));
        assert!(s.raw("tools/list", json!({"cursor": "2"})).contains("read_result"));
    }
    assert!(read(&desktop).contains("12345678901234567890123"));
    assert_eq!(parse(&code)["mcpServers"]["two"]["args"].as_array().unwrap().last().unwrap(), "a b");

    let (ok, again) = home.run(&["import", "--apply"]);
    assert!(ok && again.contains("already wrapped") && again.contains("Nothing was changed."), "{again}");

    let (ok, undone) = home.run(&["undo"]);
    assert!(ok && undone.contains("+ far: restored"), "{undone}");
    assert_eq!([read(&desktop), read(&grok)], old, "byte for byte");
    assert_eq!(parse(&code), before);
    let left: Vec<_> = [desktop.parent().unwrap(), grok.parent().unwrap(), &home.path("resultlens")]
        .into_iter()
        .flat_map(|d| std::fs::read_dir(d).into_iter().flatten().flatten())
        .map(|f| f.file_name().into_string().unwrap())
        .filter(|n| n.contains("backup") || n.contains("tmp") || n.contains("claude-code"))
        .collect();
    assert!(left.is_empty(), "no copies of secrets stay behind: {left:?}");
}

/// Zed keeps its servers among all other settings, with comments.
#[test]
fn comments_and_other_settings_stay() {
    let home = Home::new("zed");
    let (config, folder) = match (cfg!(windows), cfg!(target_os = "macos")) {
        (true, _) => ("roaming/Zed/settings.json", "roaming/Zed"),
        (_, true) => (".config/zed/settings.json", ".config/zed"),
        _ => ("zed/settings.json", "zed"),
    };
    let fake = json!(fake()).to_string();
    let old = format!(
        "// Zed settings\n{{\n  \"theme\": \"One\", // {{ mine\n  \"context_servers\": {{\n    /* local */\n    \"one\": {{ \"command\": {fake} }},\n    \"ext\": {{ \"settings\": {{}} }},\n  }},\n}}\n"
    );
    let path = home.write(config, &old);
    let (ok, out) = home.run(&["import", "--client", "zed", "--lazy", "--apply"]);
    assert!(ok && out.contains("+ one: wrapped") && out.contains("ext: skipped"), "{out}");
    assert!(out.contains("Permissions"), "{out}");
    let new = read(&path);
    let (head, tail) = old.split_once(&format!("{{ \"command\": {fake} }}")).unwrap();
    let entry = new.strip_prefix(head).and_then(|n| n.strip_suffix(tail)).expect("only the entry changes");
    assert!(entry.contains("\n      \"args\": [\n        \"wrap\""), "{entry}");
    start(&home, &serde_json::from_str(entry).unwrap());

    // A new comment survives, at the cost of a leftover backup.
    std::fs::write(&path, new.replace("/* local */", "/* my own */")).unwrap();
    let (ok, out) = home.run(&["undo"]);
    let restored = read(&path);
    assert!(ok && restored.contains("/* my own */") && !restored.contains("wrap"), "{out}\n{restored}");
    let backup = home.path(folder).join("settings.json.resultlens-backup");
    assert_eq!(read(&backup), old);

    std::fs::write(&path, &old).unwrap();
    assert!(home.run(&["import", "--apply"]).0 && read(&path) != old);
    assert!(home.run(&["undo"]).0 && read(&path) == old && !backup.exists());
}

#[test]
fn cline_and_lm_studio() {
    let home = Home::new("cline");
    let server = Server::start(None);
    let cline = json!({"mcpServers": {
        "flat": {"type": "streamableHttp", "url": server.url(), "autoApprove": ["x"]},
        "old": {"url": server.url()},
        "nested": {"transport": {"type": "stdio", "command": fake()}, "disabled": true}}});
    let cline_path = home.write(".cline/data/settings/cline_mcp_settings.json", &cline.to_string());
    let studio_path =
        home.write(".lmstudio/mcp.json", &json!({"mcpServers": {"far": {"url": server.url()}}}).to_string());
    let (ok, out) = home.run(&["import", "--apply"]);
    assert!(ok && out.contains("old: skipped, it uses the \"sse\""), "{out}");
    for name in ["flat", "nested", "far"] {
        assert!(out.contains(&format!("+ {name}: wrapped")), "{out}");
    }
    start(&home, &parse(&cline_path)["mcpServers"]["flat"]);
    start(&home, &parse(&cline_path)["mcpServers"]["nested"]["transport"]);
    start(&home, &parse(&studio_path)["mcpServers"]["far"]);

    // Another entry was added, so the old file cannot simply come back.
    let mut root = parse(&cline_path);
    root["mcpServers"]["new"] = json!({"command": "z"});
    std::fs::write(&cline_path, root.to_string()).unwrap();
    assert!(home.run(&["undo"]).0);
    let mut want = cline;
    want["mcpServers"]["new"] = json!({"command": "z"});
    assert_eq!(parse(&cline_path), want);
}

#[test]
fn undo_keeps_what_was_changed_since() {
    let home = Home::new("undo");
    let path = home.write("mcp.json", r#"{"mcpServers": {"a": {"command": "x"}, "b": {"command": "y"}}}"#);
    let file = path.to_str().unwrap();
    let (ok, out) = home.run(&["import", "b", "--file", file, "--apply"]);
    assert!(ok && !out.contains("a:"), "{out}");
    let mut root = parse(&path);
    assert_eq!(root["mcpServers"]["a"], json!({"command": "x"}));
    root["mcpServers"]["c"] = json!({"command": "z"});
    root["mcpServers"]["b"]["env"] = json!({"NEW": "1"});
    std::fs::write(&path, root.to_string()).unwrap();

    let (ok, out) = home.run(&["undo", "--dry-run", "--file", file]);
    assert!(ok && out.contains("+ b: would be restored") && parse(&path) == root, "{out}");
    let (ok, out) = home.run(&["undo", "--file", file]);
    assert!(ok && out.contains("resultlens-backup"), "{out}");
    let want = json!({"mcpServers": {"a": {"command": "x"}, "b": {"command": "y", "env": {"NEW": "1"}},
                                     "c": {"command": "z"}}});
    assert_eq!(parse(&path), want);
}

#[test]
fn trouble_does_not_lose_entries() {
    let home = Home::new("trouble");
    let before = json!({"mcpServers": {"a": {"command": "x"}}});
    let code = home.write(".claude.json", &before.to_string());
    let import = ["import", "--client", "claude-code", "--apply"];

    let (ok, out) = output(home.command(&import).env("FAKE_REFUSES", "1"));
    assert!(!ok && out.contains("nothing was changed") && out.contains("not today"), "{out}");
    assert_eq!(parse(&code), before);
    let (ok, out) = output(home.command(&import).env("CLAUDECODE", "1"));
    assert!(!ok && out.contains("normal terminal"), "{out}");
    let (ok, out) = output(home.command(&import).env("PATH", ""));
    assert!(!ok && out.contains("cannot find the `claude` command"), "{out}");
    assert_eq!(parse(&code), before);

    let broken = "{\"mcpServers\": {\"a\": {\"command\": \"x\"}}";
    let path = home.write("c.json", broken);
    let (ok, out) = home.run(&["import", "--apply", "--file", path.to_str().unwrap()]);
    assert!(!ok && out.contains("not valid JSON") && read(&path) == broken, "{out}");
    let (ok, out) = home.run(&["import", "--client", "cursor"]);
    assert!(!ok && out.contains("Grok Build has no configuration"), "{out}");
    let (ok, out) = home.run(&["import", "nope"]);
    assert!(!ok && out.contains("no such server"), "{out}");
}
