//! Clients that keep their servers in a JSON file.
//!
//! Only the entries themselves are replaced, as such a file can hold comments and other settings.

use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use super::entry::same;
use crate::json::{Json, without_comments};

pub const CLINE_FILE: &str = "cline_mcp_settings.json";

/// Zed has its own name for them.
const KEYS: [&str; 2] = ["mcpServers", "context_servers"];

pub struct ConfigFile {
    /// With links resolved, so that a linked file is changed and not replaced.
    path: PathBuf,
    text: String,
    /// The text with spaces instead of comments.
    plain: String,
    root: Json,
}

impl ConfigFile {
    pub fn read(path: &Path) -> Result<ConfigFile> {
        let path = std::fs::canonicalize(path).with_context(|| format!("cannot open {}", path.display()))?;
        let text =
            std::fs::read_to_string(&path).with_context(|| format!("cannot read {}", path.display()))?;
        ConfigFile::parse(path, text)
    }

    fn parse(path: PathBuf, text: String) -> Result<ConfigFile> {
        let plain = without_comments(&text);
        let Some(root @ Json::Obj(_)) = Json::parse(&plain) else {
            bail!("{} is not valid JSON, so it is left alone", path.display());
        };
        Ok(ConfigFile { path, text, plain, root })
    }

    pub fn servers(&self) -> &[(String, Json)] {
        servers(&self.root)
    }

    /// Cline has some rules of its own.
    pub fn is_cline(&self) -> bool {
        self.path.file_name().is_some_and(|n| n == CLINE_FILE)
    }

    /// Replaces entries. Keeps a copy of the file from before the first change.
    pub fn wrap(self, changes: &[(String, Json)]) -> Result<()> {
        if !self.servers().iter().any(|(_, e)| super::entry::is_wrapped(e)) {
            let backup = self.backup();
            std::fs::copy(&self.path, &backup)
                .with_context(|| format!("cannot write the backup {}", backup.display()))?;
        }
        self.write(&self.with(changes))
    }

    /// Replaces entries, and restores the file as it was if nothing else has changed since.
    /// Returns the backup if it had to be kept.
    pub fn unwrap(self, changes: &[(String, Json)]) -> Result<Option<PathBuf>> {
        let text = self.with(changes);
        let backup = self.backup();
        let old = ConfigFile::read(&backup).ok();
        if let Some(old) = old.as_ref().filter(|old| self.came_from(old, changes, &text)) {
            self.write(&old.text)?;
            std::fs::remove_file(&backup).with_context(|| format!("cannot remove {}", backup.display()))?;
            return Ok(None);
        }
        self.write(&text)?;
        Ok(old.map(|_| backup))
    }

    /// Whether `old` is this file without the proxy. `text` is this file with the changes made.
    fn came_from(&self, old: &ConfigFile, changes: &[(String, Json)], text: &str) -> bool {
        let current: Vec<_> =
            self.servers().iter().filter(|(n, _)| changes.iter().any(|(m, _)| n == m)).cloned().collect();
        if old.with(&current) == self.text {
            return true;
        }
        // The client may have written the file anew. New comments would get lost.
        self.plain == self.text
            && ConfigFile::parse(self.path.clone(), text.to_owned())
                .is_ok_and(|new| same_servers(&old.root, &new.root))
    }

    /// The text with some entries replaced. All else stays as it is, including comments.
    fn with(&self, changes: &[(String, Json)]) -> String {
        let indent = self.text.lines().find_map(|l| {
            let space = &l[..l.len() - l.trim_start().len()];
            (!space.is_empty() && !l.trim().is_empty()).then_some(space)
        });
        let start = self.plain.find('{').unwrap_or_default();
        let top = Json::members(&self.plain, start).unwrap_or_default();
        let all = KEYS.iter().find_map(|key| top.iter().find(|(k, _)| k == key));
        let entries = all.and_then(|(_, at)| Json::members(&self.plain, at.start)).unwrap_or_default();
        let mut text = self.text.clone();
        // From the end, so that the positions stay right.
        for (name, at) in entries.into_iter().rev() {
            let Some((_, new)) = changes.iter().find(|(n, _)| *n == name) else { continue };
            let new = match indent {
                Some(indent) => {
                    let line = self.text[..at.start].rsplit('\n').next().unwrap_or_default();
                    new.to_pretty(indent, &line[..line.len() - line.trim_start().len()])
                }
                None => new.to_text(),
            };
            text.replace_range(at, &new);
        }
        text
    }

    fn backup(&self) -> PathBuf {
        let mut name = self.path.clone().into_os_string();
        name.push(".resultlens-backup");
        name.into()
    }

    /// Replaces the file in one step, so that it is never half written.
    fn write(&self, text: &str) -> Result<()> {
        // The client may have saved something in the meantime.
        if std::fs::read_to_string(&self.path).ok().as_deref() != Some(&self.text) {
            bail!("{} changed just now; try again", self.path.display());
        }
        let mut temp = self.path.clone().into_os_string();
        temp.push(format!(".{}.tmp", std::process::id()));
        let temp = PathBuf::from(temp);
        let replace = || {
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
            let mut file = options.open(&temp)?;
            file.write_all(text.as_bytes())?;
            file.sync_all()?;
            drop(file);
            std::fs::set_permissions(&temp, std::fs::metadata(&self.path)?.permissions())?;
            std::fs::rename(&temp, &self.path)
        };
        replace()
            .inspect_err(|_| drop(std::fs::remove_file(&temp)))
            .with_context(|| format!("cannot write {}", self.path.display()))
    }
}

fn servers(root: &Json) -> &[(String, Json)] {
    match KEYS.iter().find_map(|key| root.get(key)) {
        Some(Json::Obj(servers)) => servers,
        _ => &[],
    }
}

fn same_servers(a: &Json, b: &Json) -> bool {
    let without = |root: &Json| {
        let mut root = root.clone();
        KEYS.iter().for_each(|key| root.remove(key));
        root
    };
    let (x, y) = (servers(a), servers(b));
    without(a) == without(b)
        && x.len() == y.len()
        && x.iter().zip(y).all(|((n, e), (m, f))| n == m && same(e, f))
}
