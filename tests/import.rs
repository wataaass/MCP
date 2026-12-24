//! Drives `import` and `undo` with a home folder made for the test.

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;

use common::{Server, Session, TempDir, fake};
use serde_json::{Value, json};

struct Home(TempDir);

impl Home {
    fn new(name: &str) -> Home {
        // Links in the path would make the project folder look different to `claude`.
        let dir = TempDir::new(name);
        let home = Home(TempDir(std::fs::canonicalize(&dir.0).unwrap()));
        std::mem::forget(dir);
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
        cmd.env("PATH", self.path("bin")).env("NO_PROXY", "127.0.0.1").env_remove("CLAUDECODE");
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

    let commented = "{ // mine\n \"mcpServers\": {\"a\": {\"command\": \"x\"}}}";
    let path = home.write("c.json", commented);
    let (ok, out) = home.run(&["import", "--apply", "--file", path.to_str().unwrap()]);
    assert!(!ok && out.contains("comments") && read(&path) == commented, "{out}");
    let (ok, out) = home.run(&["import", "--client", "cursor"]);
    assert!(!ok && out.contains("Grok Build has no configuration"), "{out}");
    let (ok, out) = home.run(&["import", "nope"]);
    assert!(!ok && out.contains("no such server"), "{out}");
}
