//! The optional settings file. Any mistake in it is an error: ignoring a misspelled rule would
//! leave a tool open that the user believes is blocked.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::Deserialize;

use crate::policy::{Pattern, Policy};

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Config {
    /// Results above this many tokens are condensed.
    pub threshold_tokens: usize,
    pub stats: bool,
    /// Show the model a list of names instead of every tool definition.
    pub lazy: bool,
    pub policy: Policy,
    pub tools: BTreeMap<String, Tool>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tool {
    pub compress: bool,
}

impl Default for Config {
    fn default() -> Config {
        Config {
            threshold_tokens: 10_000,
            stats: true,
            lazy: false,
            policy: Policy::default(),
            tools: BTreeMap::new(),
        }
    }
}

impl Config {
    /// Reads `path`, or the default file if there is one.
    pub fn load(path: Option<&Path>) -> Result<Config> {
        let (path, required) = match path {
            Some(p) => (p.to_owned(), true),
            None => (config_dir()?.join("config.toml"), false),
        };
        let text = match std::fs::read_to_string(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && !required => return Ok(Config::default()),
            r => r.with_context(|| format!("cannot read {}", path.display()))?,
        };
        Config::parse(&text).with_context(|| format!("invalid settings in {}", path.display()))
    }

    pub fn parse(text: &str) -> Result<Config> {
        let config: Config = toml::from_str(text)?;
        for name in config.tools.keys() {
            Pattern::try_from(name.clone()).map_err(anyhow::Error::msg)?;
        }
        Ok(config)
    }

    /// A tool can match several patterns; one that turns compression off is enough.
    pub fn compresses(&self, server: &str, tool: &str) -> bool {
        !self.tools.iter().any(|(name, t)| {
            !t.compress && Pattern::try_from(name.clone()).is_ok_and(|p| p.matches(server, tool))
        })
    }
}

/// `~/.config/resultlens`, or `%APPDATA%\resultlens` on Windows.
pub fn config_dir() -> Result<PathBuf> {
    dir("XDG_CONFIG_HOME", "APPDATA", ".config")
}

/// `~/.local/state/resultlens`, or `%LOCALAPPDATA%\resultlens` on Windows.
pub fn state_dir() -> Result<PathBuf> {
    dir("XDG_STATE_HOME", "LOCALAPPDATA", ".local/state")
}

fn dir(xdg: &str, windows: &str, home: &str) -> Result<PathBuf> {
    let var = |name: &str| std::env::var_os(name).map(PathBuf::from).filter(|p| p.is_absolute());
    let base = var(xdg)
        .or_else(|| if cfg!(windows) { var(windows) } else { None })
        .or_else(|| std::env::home_dir().map(|h| h.join(home)))
        .context("cannot find your home directory")?;
    Ok(base.join("resultlens"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_documented_example() {
        let c = Config::parse(
            r#"
            threshold_tokens = 3000
            [policy]
            read_only = true
            deny  = ["github.delete_*"]
            allow = ["github.create_issue"]
            [tools."github.get_file_contents"]
            compress = false
            "#,
        )
        .unwrap();
        assert!(c.threshold_tokens == 3000 && c.stats && c.policy.read_only);
        assert!(!c.compresses("github", "get_file_contents") && c.compresses("github", "list_issues"));
        assert_eq!(Config::parse("").unwrap().threshold_tokens, 10_000);
    }

    #[test]
    fn refuses_mistakes() {
        for bad in [
            "[policy]\ndenny = [\"a.b\"]",
            "[policy]\ndeny = [\"delete_*\"]",
            "[policy]\ndeny = \"a.b\"",
            "read_only = true",
            "[tools.get]\ncompress = false",
            "[tools.\"a.b\"]\ncompres = false",
        ] {
            assert!(Config::parse(bad).is_err(), "{bad}");
        }
        assert!(Config::load(Some(Path::new("/no/such/file.toml"))).is_err());
    }
}
