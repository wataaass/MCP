//! Claude Code keeps its servers in a file with much else, such as the account. That file is
//! only read here; changes go through the `claude mcp` command.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};

use super::entry::same;
use crate::json::Json;

/// Fields that `claude mcp add-json` keeps. It drops others without a word.
const KEPT: [&str; 8] = ["type", "command", "args", "env", "url", "headers", "timeout", "alwaysLoad"];

#[derive(Debug, Clone, PartialEq)]
pub enum Scope {
    User,
    /// For one project, but not shared with others.
    Local(PathBuf),
}

type Servers = Vec<(String, Json)>;

pub struct ClaudeCode {
    path: PathBuf,
}

impl ClaudeCode {
    pub fn new(path: PathBuf) -> ClaudeCode {
        ClaudeCode { path }
    }

    /// Every place with servers in it.
    pub fn servers(&self) -> Result<Vec<(Scope, Servers)>> {
        let text = std::fs::read_to_string(&self.path)
            .with_context(|| format!("cannot read {}", self.path.display()))?;
        let root = Json::parse(&text).with_context(|| format!("{} is not JSON", self.path.display()))?;
        let of = |v: &Json| match v.get("mcpServers") {
            Some(Json::Obj(m)) => m.clone(),
            _ => Vec::new(),
        };
        let mut all = vec![(Scope::User, of(&root))];
        if let Some(Json::Obj(projects)) = root.get("projects") {
            all.extend(projects.iter().map(|(dir, p)| (Scope::Local(dir.into()), of(p))));
        }
        all.retain(|(_, servers)| !servers.is_empty());
        Ok(all)
    }

    /// Finds the command, and makes sure that it will do what we ask.
    pub fn command() -> Result<PathBuf> {
        if std::env::var_os("CLAUDECODE").is_some() {
            bail!("Claude Code does not accept this from inside a session; use a normal terminal");
        }
        which::which("claude").context("cannot find the `claude` command, which is needed to change this")
    }

    /// Replaces one entry. There is no command for that, so it is removed and added again.
    /// `saved` holds the old entry until that has worked.
    pub fn replace(
        &self,
        claude: &Path,
        scope: &Scope,
        name: &str,
        old: &Json,
        new: &Json,
        saved: &Path,
    ) -> Result<()> {
        save(saved, &old.to_pretty("  ", ""))?;
        let result = remove(claude, scope, name)
            .and_then(|()| add(claude, scope, name, new))
            .and_then(|()| self.check(scope, name, new));
        if let Err(e) = result {
            if self.check(scope, name, old).is_err() {
                let _ = remove(claude, scope, name);
                if let Err(again) = add(claude, scope, name, old).and_then(|()| self.check(scope, name, old))
                {
                    let place = saved.display();
                    bail!("{e:#}. The old entry could not be put back ({again:#}); it is in {place}");
                }
            }
            let _ = std::fs::remove_file(saved);
            return Err(e.context("nothing was changed"));
        }
        std::fs::remove_file(saved).with_context(|| format!("cannot remove {}", saved.display()))
    }

    /// Whether the entry is now what it should be.
    fn check(&self, scope: &Scope, name: &str, want: &Json) -> Result<()> {
        let servers = self.servers()?;
        let found =
            servers.iter().find(|(s, _)| s == scope).and_then(|(_, m)| m.iter().find(|(n, _)| n == name));
        match found {
            Some((_, got)) if same(got, want) => Ok(()),
            _ => bail!("Claude Code did not save the entry as it was given"),
        }
    }
}

/// Why this entry cannot be replaced without a loss.
pub fn refuse(scope: &Scope, entry: &Json) -> Option<String> {
    if let Scope::Local(dir) = scope
        && !dir.is_dir()
    {
        return Some("its project folder is gone".into());
    }
    let Json::Obj(members) = entry else { return None };
    let lost = members.iter().map(|(k, _)| k.as_str()).find(|k| !KEPT.contains(k))?;
    Some(format!("Claude Code would lose its setting {lost:?}"))
}

fn save(path: &Path, text: &str) -> Result<()> {
    let write = || {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut options = std::fs::OpenOptions::new();
        // An existing file is all that is left of an entry, so it must not be overwritten.
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        options.open(path)?.write_all(text.as_bytes())
    };
    write().with_context(|| format!("cannot write {}", path.display()))
}

fn remove(claude: &Path, scope: &Scope, name: &str) -> Result<()> {
    run(claude, scope, "remove", &[name], None)
}

fn add(claude: &Path, scope: &Scope, name: &str, entry: &Json) -> Result<()> {
    // Through the input, as other programs can see arguments.
    run(claude, scope, "add-json", &[name, "-"], Some(entry.to_text()))
}

fn run(claude: &Path, scope: &Scope, verb: &str, args: &[&str], input: Option<String>) -> Result<()> {
    let mut cmd = Command::new(claude);
    cmd.args(["mcp", verb, "-s", if *scope == Scope::User { "user" } else { "local" }]).args(args);
    if let Scope::Local(dir) = scope {
        cmd.current_dir(dir);
    }
    cmd.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped());
    let mut child = cmd.spawn().context("cannot run `claude`")?;
    let mut stdin = child.stdin.take().expect("stdin is piped");
    if let Some(input) = input {
        // If this fails, the command has ended, and its message says why.
        let _ = stdin.write_all(input.as_bytes());
    }
    drop(stdin);
    let out = child.wait_with_output()?;
    if !out.status.success() {
        bail!("`claude mcp {verb}` failed: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(())
}
