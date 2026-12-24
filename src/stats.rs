//! Local record of token counts. It holds server and tool names, times and numbers, never
//! arguments or results, and it never leaves the machine.

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::tokens;

const FILE: &str = "stats.jsonl";
const OLD_FILE: &str = "stats.old.jsonl";
const MAX_FILE: u64 = 5 << 20;

/// Something worth counting, reported by the filter.
#[derive(Debug, PartialEq)]
pub enum Event {
    /// A result that went through as it was. Its text is counted later, off the message path.
    Unchanged {
        tool: String,
        text: String,
    },
    Condensed {
        tool: String,
        original: usize,
        sent: usize,
    },
    Read {
        tool: String,
        sent: usize,
    },
    Blocked {
        tool: String,
    },
}

#[derive(Debug, Serialize, Deserialize)]
struct Record {
    /// Unix time in seconds.
    t: u64,
    server: String,
    tool: String,
    kind: Kind,
    #[serde(default, skip_serializing_if = "is_zero")]
    original: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    sent: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Unchanged,
    Condensed,
    Read,
    Blocked,
}

#[expect(clippy::trivially_copy_pass_by_ref, reason = "serde passes a reference")]
fn is_zero(n: &usize) -> bool {
    *n == 0
}

/// Counts and writes on its own thread, so recording never delays a message.
pub struct Recorder {
    events: Option<Sender<Event>>,
    done: Receiver<()>,
}

impl Recorder {
    pub fn start(dir: &Path, server: &str) -> Result<Recorder> {
        let mut file = open(dir).with_context(|| format!("cannot write to {}", dir.display()))?;
        let (events, inbox) = channel::<Event>();
        let (finished, done) = channel();
        let server = server.to_owned();
        std::thread::spawn(move || {
            for event in inbox {
                let mut line = serde_json::to_vec(&record(&server, event)).expect("plain data");
                line.push(b'\n');
                // One write per line keeps lines whole when several proxies share the file.
                let _ = file.write_all(&line);
            }
            let _ = finished.send(());
        });
        Ok(Recorder { events: Some(events), done })
    }

    pub fn record(&self, event: Event) {
        if let Some(events) = &self.events {
            let _ = events.send(event);
        }
    }

    /// Waits briefly for what is still queued.
    pub fn finish(mut self) {
        self.events = None;
        let _: Result<(), RecvTimeoutError> = self.done.recv_timeout(Duration::from_secs(1));
    }
}

fn open(dir: &Path) -> std::io::Result<File> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join(FILE);
    if path.metadata().is_ok_and(|m| m.len() > MAX_FILE) {
        let _ = std::fs::rename(&path, dir.join(OLD_FILE));
    }
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}

fn record(server: &str, event: Event) -> Record {
    let (tool, kind, original, sent) = match event {
        Event::Unchanged { tool, text } => {
            let n = tokens::count(&text);
            (tool, Kind::Unchanged, n, n)
        }
        Event::Condensed { tool, original, sent } => (tool, Kind::Condensed, original, sent),
        Event::Read { tool, sent } => (tool, Kind::Read, 0, sent),
        Event::Blocked { tool } => (tool, Kind::Blocked, 0, 0),
    };
    Record { t: now(), server: server.to_owned(), tool, kind, original, sent }
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

#[derive(Default)]
struct Sum {
    calls: usize,
    condensed: usize,
    original: usize,
    sent: usize,
    reads: usize,
    blocked: usize,
}

impl Sum {
    fn add(&mut self, r: &Record) {
        self.original += r.original;
        self.sent += r.sent;
        match r.kind {
            Kind::Unchanged => self.calls += 1,
            Kind::Condensed => {
                self.calls += 1;
                self.condensed += 1;
            }
            Kind::Read => self.reads += 1,
            Kind::Blocked => self.blocked += 1,
        }
    }

    fn row(&self, name: &str, width: usize) -> String {
        let change = if self.original == 0 {
            "-".to_owned()
        } else {
            let n = ((self.sent as f64 / self.original as f64 - 1.0) * 100.0).round();
            if n == 0.0 { "0%".to_owned() } else { format!("{n:+}%") }
        };
        format!(
            "{name:width$} {:>6} {:>9} {:>6} {:>7} {:>9} {:>9} {change:>7}\n",
            self.calls,
            self.condensed,
            self.reads,
            self.blocked,
            tokens::human(self.original),
            tokens::human(self.sent),
        )
    }
}

/// Text for `resultlens stats`.
pub fn report(dir: &Path, days: Option<u64>) -> Result<String> {
    let since = days.map_or(0, |d| now().saturating_sub(d.saturating_mul(86_400)));
    let mut tools: BTreeMap<String, Sum> = BTreeMap::new();
    let mut total = Sum::default();
    for path in [dir.join(OLD_FILE), dir.join(FILE)] {
        let text = match std::fs::read(&path) {
            Ok(b) => String::from_utf8_lossy(&b).into_owned(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e).with_context(|| format!("cannot read {}", path.display())),
        };
        // Skip lines that a crash cut short.
        for r in text.lines().filter_map(|l| serde_json::from_str::<Record>(l).ok()) {
            if r.t >= since {
                tools.entry(format!("{}.{}", r.server, r.tool)).or_default().add(&r);
                total.add(&r);
            }
        }
    }
    let file: PathBuf = dir.join(FILE);
    if tools.is_empty() {
        return Ok(format!("Nothing recorded yet in {}\n", file.display()));
    }
    let mut rows: Vec<(String, Sum)> = tools.into_iter().collect();
    rows.sort_by(|a, b| b.1.original.cmp(&a.1.original).then_with(|| a.0.cmp(&b.0)));
    let width = rows.iter().map(|(n, _)| n.chars().count()).max().unwrap_or(0).max(5);
    let mut out = format!(
        "{:width$} {:>6} {:>9} {:>6} {:>7} {:>9} {:>9} {:>7}\n",
        "tool", "calls", "condensed", "reads", "blocked", "original", "sent", "change"
    );
    for (name, sum) in &rows {
        out += &sum.row(name, width);
    }
    out += &total.row("total", width);
    out += &format!(
        "\nOriginal: tokens the servers returned. Sent: tokens passed on, including read_result.\n\
         Tokens are estimates (o200k_base). The cost of extra round trips is not included, and a\n\
         client that saves large results to files would avoid part of the original anyway.\n\
         Recorded in {}\n",
        file.display()
    );
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_and_reports() {
        let dir = std::env::temp_dir().join(format!("resultlens-stats-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(report(&dir, None).unwrap().starts_with("Nothing recorded"));
        for _ in 0..2 {
            let r = Recorder::start(&dir, "gh").unwrap();
            r.record(Event::Condensed { tool: "list".into(), original: 10_000, sent: 1000 });
            r.record(Event::Read { tool: "list".into(), sent: 500 });
            r.record(Event::Unchanged { tool: "get".into(), text: "SECRET hello".into() });
            r.record(Event::Blocked { tool: "delete".into() });
            r.finish();
        }
        let mut raw = std::fs::read_to_string(dir.join(FILE)).unwrap();
        assert!(raw.lines().count() == 8 && !raw.contains("SECRET"), "{raw}");
        raw += "{\"t\":1,\"server\":\"old\",\"tool\":\"x\",\"kind\":\"blocked\"}\n{\"t\":99,\"ser";
        std::fs::write(dir.join(FILE), raw).unwrap();

        let words = |s: &str, name: &str| {
            let line = s.lines().find(|l| l.starts_with(name)).unwrap_or_else(|| panic!("{name}\n{s}"));
            line.split_whitespace().collect::<Vec<_>>().join(" ")
        };
        let all = report(&dir, None).unwrap();
        assert_eq!(words(&all, "gh.list"), "gh.list 2 2 2 0 20.0k 3.0k -85%");
        assert_eq!(words(&all, "gh.delete"), "gh.delete 0 0 0 2 0 0 -");
        assert!(words(&all, "gh.get").ends_with("0%") && all.contains("old.x"));
        assert!(!report(&dir, Some(7)).unwrap().contains("old.x"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
