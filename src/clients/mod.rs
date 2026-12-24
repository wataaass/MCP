//! Finds the MCP servers that are set up in AI clients, and puts the proxy in front of them.

pub mod claude_code;
pub mod entry;
pub mod file;

use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use clap::ValueEnum;

use crate::json::Json;
use crate::proxy::http::{self, Probe};
use claude_code::{ClaudeCode, Scope};
use file::ConfigFile;

#[derive(Debug, Clone, Copy, PartialEq, ValueEnum)]
pub enum Client {
    ClaudeCode,
    ClaudeDesktop,
    /// Called Cursor until November 2026
    #[value(alias = "cursor")]
    GrokBuild,
}

/// What to do, and with which servers.
pub struct Request {
    pub clients: Vec<Client>,
    pub files: Vec<PathBuf>,
    /// Empty for all servers.
    pub names: Vec<String>,
    pub undo: bool,
    pub apply: bool,
    pub exe: String,
    /// For entries on their way through `claude mcp`.
    pub state_dir: PathBuf,
}

/// One place with server entries.
enum Place {
    File(ConfigFile),
    ClaudeCode(Scope),
}

/// Returns whether everything went well.
pub async fn run(request: &Request) -> Result<bool> {
    let places = places(request)?;
    if places.is_empty() {
        println!("No client with MCP servers was found. Use --file for another configuration file.");
        return Ok(true);
    }
    let mut good = true;
    let mut found = 0;
    let mut changed = 0;
    for (title, place, servers) in places {
        let wanted = |(name, _): &&(String, Json)| request.names.is_empty() || request.names.contains(name);
        let servers: Vec<_> = servers.iter().filter(wanted).collect();
        if servers.is_empty() {
            continue;
        }
        println!("{title}");
        let mut changes = Vec::new();
        for (name, entry) in servers {
            found += 1;
            let result = match (&place, request.undo) {
                (_, true) => match entry::unwrap(entry) {
                    Some(result) => result,
                    None => Err("not wrapped".into()),
                },
                (Place::ClaudeCode(scope), false) if !entry::is_wrapped(entry) => {
                    match claude_code::refuse(scope, entry) {
                        Some(why) => Err(why),
                        None => wrap(request, name, entry).await,
                    }
                }
                (_, false) => wrap(request, name, entry).await,
            };
            match result {
                Ok(new) => changes.push((name.clone(), entry.clone(), new)),
                Err(why) => println!("  - {name}: skipped, {why}"),
            }
        }
        if !request.apply {
            for (name, ..) in &changes {
                println!("  + {name}: would be {}", if request.undo { "restored" } else { "wrapped" });
            }
            changed += changes.len();
            continue;
        }
        for (name, result) in apply(request, place, changes) {
            match result {
                Ok(()) => {
                    println!("  + {name}: {}", if request.undo { "restored" } else { "wrapped" });
                    changed += 1;
                }
                Err(e) => {
                    println!("  ! {name}: {e:#}");
                    good = false;
                }
            }
        }
    }
    println!();
    if found == 0 {
        println!("There is no such server.");
        good = false;
    } else if changed == 0 {
        println!("Nothing was changed.");
    } else if !request.apply {
        let how = if request.undo { "Run this without --dry-run" } else { "Add --apply" };
        println!("Nothing was changed yet. {how} to do this. Quit your client first, as some save their");
        println!("configuration when they end.");
    } else if request.undo {
        println!("Start your client again to use the original servers.");
    } else {
        println!("Start your client again to use the proxy. `resultlens undo` reverses this.");
    }
    Ok(good)
}

async fn wrap(request: &Request, name: &str, entry: &Json) -> Result<Json, String> {
    let new = entry::wrap(&request.exe, name, entry)?;
    if entry.get("command").is_none() {
        let (url, headers) = entry::remote(entry)?;
        // Only the client can fill in variables, so such servers cannot be tried.
        let open = url.contains("${") || headers.iter().any(|(_, v)| v.contains("${"));
        if !open {
            match http::probe(&url, &headers).await {
                Probe::Works => {}
                Probe::Refused if headers.is_empty() => return Err(entry::LOGIN.into()),
                Probe::Refused => return Err("the server does not accept its credentials".into()),
                Probe::Fails(why) => return Err(why),
            }
        }
    }
    Ok(new)
}

type Outcome = (String, Result<()>);

fn apply(request: &Request, place: Place, changes: Vec<(String, Json, Json)>) -> Vec<Outcome> {
    if changes.is_empty() {
        return Vec::new();
    }
    let result = match place {
        Place::File(file) => {
            let new: Vec<_> = changes.iter().map(|(name, _, new)| (name.clone(), new.clone())).collect();
            if request.undo {
                file.unwrap(&new).map(|kept| {
                    if let Some(kept) = kept {
                        println!(
                            "  The file has changed since, so its old copy was kept: {}",
                            kept.display()
                        );
                    }
                })
            } else {
                file.wrap(&new)
            }
        }
        Place::ClaudeCode(scope) => match (ClaudeCode::command(), claude_code_file()) {
            (Ok(claude), Ok(path)) => {
                let code = ClaudeCode::new(path);
                let one = |(name, old, new): (String, Json, Json)| {
                    let saved = request.state_dir.join(format!("claude-code-{name}.json"));
                    let result = code.replace(&claude, &scope, &name, &old, &new, &saved);
                    (name, result)
                };
                return changes.into_iter().map(one).collect();
            }
            (Err(e), _) | (_, Err(e)) => Err(e),
        },
    };
    match result {
        Ok(()) => changes.into_iter().map(|(name, ..)| (name, Ok(()))).collect(),
        Err(e) => vec![("not changed".into(), Err(e))],
    }
}

type Found = (String, Place, Vec<(String, Json)>);

fn places(request: &Request) -> Result<Vec<Found>> {
    let mut places = Vec::new();
    let mut add_file = |title: String, path: &PathBuf| -> Result<()> {
        let file = ConfigFile::read(path)?;
        let servers = file.servers().to_vec();
        if !servers.is_empty() {
            places.push((title, Place::File(file), servers));
        }
        Ok(())
    };
    for path in &request.files {
        add_file(path.display().to_string(), path)?;
    }
    // A client that was not asked for by name does not have to be there.
    let asked = !request.clients.is_empty();
    let all = if asked || !request.files.is_empty() { &request.clients } else { Client::value_variants() };
    let mut code = false;
    for client in all {
        let (name, files) = match client {
            Client::ClaudeCode => {
                code = true;
                continue;
            }
            Client::ClaudeDesktop => ("Claude Desktop", claude_desktop_files()?),
            Client::GrokBuild => ("Grok Build", vec![home()?.join(".cursor").join("mcp.json")]),
        };
        let existing: Vec<_> = files.iter().filter(|p| p.is_file()).collect();
        if existing.is_empty() && asked {
            bail!("{name} has no configuration at {}", files[0].display());
        }
        for path in existing {
            let title = format!("{name} ({})", path.display());
            if let Err(e) = add_file(title, path) {
                if asked {
                    return Err(e);
                }
                eprintln!("resultlens: warning: {name}: {e:#}");
            }
        }
    }
    let path = claude_code_file()?;
    if code && path.is_file() {
        for (scope, servers) in ClaudeCode::new(path).servers()? {
            let title = match &scope {
                Scope::User => "Claude Code (user)".to_owned(),
                Scope::Local(dir) => format!("Claude Code (local, {})", dir.display()),
            };
            places.push((title, Place::ClaudeCode(scope), servers));
        }
    } else if code && asked {
        bail!("Claude Code has no configuration at {}", path.display());
    }
    Ok(places)
}

fn home() -> Result<PathBuf> {
    std::env::home_dir().context("cannot find your home directory")
}

fn claude_code_file() -> Result<PathBuf> {
    let dir = std::env::var_os("CLAUDE_CONFIG_DIR").filter(|d| !d.is_empty()).map(PathBuf::from);
    Ok(dir.map_or_else(home, Ok)?.join(".claude.json"))
}

/// Every place where Claude Desktop can keep its configuration, the usual one first.
fn claude_desktop_files() -> Result<Vec<PathBuf>> {
    const FILE: &str = "claude_desktop_config.json";
    if cfg!(target_os = "macos") {
        return Ok(vec![home()?.join("Library/Application Support/Claude").join(FILE)]);
    }
    if !cfg!(windows) {
        let config = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).filter(|p| p.is_absolute());
        return Ok(vec![
            config.map_or_else(|| Ok(home()?.join(".config")), anyhow::Ok)?.join("Claude").join(FILE),
        ]);
    }
    let var =
        |name: &str| std::env::var_os(name).map(PathBuf::from).with_context(|| format!("{name} is not set"));
    let folders = |dir: PathBuf| std::fs::read_dir(dir).into_iter().flatten().flatten().map(|d| d.path());
    let mut files = vec![var("APPDATA")?.join("Claude").join(FILE)];
    // Since November 2026, with one folder per edition of the app.
    files.extend(folders(var("LOCALAPPDATA")?.join("Claude-Data")).map(|d| d.join(FILE)));
    // Packaged apps had a private copy of the usual folder before.
    files.extend(
        folders(var("LOCALAPPDATA")?.join("Packages"))
            .filter(|d| d.file_name().is_some_and(|n| n.to_string_lossy().contains("Claude_")))
            .map(|d| d.join("LocalCache").join("Roaming").join("Claude").join(FILE)),
    );
    Ok(files)
}
