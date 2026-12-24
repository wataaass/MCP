//! Clients that keep their servers under `mcpServers` in a JSON file of their own.

use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use super::entry::same;
use crate::json::Json;

pub struct ConfigFile {
    /// With links resolved, so that a linked file is changed and not replaced.
    path: PathBuf,
    text: String,
    root: Json,
}

impl ConfigFile {
    pub fn read(path: &Path) -> Result<ConfigFile> {
        let path = std::fs::canonicalize(path).with_context(|| format!("cannot open {}", path.display()))?;
        let text =
            std::fs::read_to_string(&path).with_context(|| format!("cannot read {}", path.display()))?;
        let root = Json::parse(text.trim_start_matches('\u{feff}'));
        let Some(root @ Json::Obj(_)) = root else {
            bail!("{} is not plain JSON (comments are not supported), so it is left alone", path.display());
        };
        Ok(ConfigFile { path, text, root })
    }

    pub fn servers(&self) -> &[(String, Json)] {
        servers(&self.root)
    }

    /// Replaces entries. Keeps a copy of the file from before the first change.
    pub fn wrap(mut self, changes: &[(String, Json)]) -> Result<()> {
        if !self.servers().iter().any(|(_, e)| super::entry::is_wrapped(e)) {
            let backup = self.backup();
            std::fs::copy(&self.path, &backup)
                .with_context(|| format!("cannot write the backup {}", backup.display()))?;
        }
        let text = self.with(changes);
        self.write(&text)
    }

    /// Replaces entries, and restores the file as it was if nothing else has changed since.
    /// Returns the backup if it had to be kept.
    pub fn unwrap(mut self, changes: &[(String, Json)]) -> Result<Option<PathBuf>> {
        let text = self.with(changes);
        let backup = self.backup();
        let old = ConfigFile::read(&backup).ok();
        if let Some(old) = old.as_ref().filter(|old| same_servers(&old.root, &self.root)) {
            self.write(&old.text)?;
            std::fs::remove_file(&backup).with_context(|| format!("cannot remove {}", backup.display()))?;
            return Ok(None);
        }
        self.write(&text)?;
        Ok(old.map(|_| backup))
    }

    fn with(&mut self, changes: &[(String, Json)]) -> String {
        if let Some(Json::Obj(all)) = self.root.get_mut("mcpServers") {
            for (name, entry) in all {
                if let Some((_, new)) = changes.iter().find(|(n, _)| n == name) {
                    *entry = new.clone();
                }
            }
        }
        let indent = self.text.lines().find_map(|l| {
            let space = &l[..l.len() - l.trim_start().len()];
            (!space.is_empty() && !l.trim().is_empty()).then_some(space)
        });
        let mut text = self.root.to_pretty(indent.unwrap_or("  "));
        if self.text.ends_with('\n') {
            text.push('\n');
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
    match root.get("mcpServers") {
        Some(Json::Obj(servers)) => servers,
        _ => &[],
    }
}

fn same_servers(a: &Json, b: &Json) -> bool {
    let without = |root: &Json| {
        let mut root = root.clone();
        root.remove("mcpServers");
        root
    };
    let (x, y) = (servers(a), servers(b));
    without(a) == without(b)
        && x.len() == y.len()
        && x.iter().zip(y).all(|((n, e), (m, f))| n == m && same(e, f))
}
