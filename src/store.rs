//! In-memory cache of full results. Nothing is written to disk.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::json::Json;

const MAX_BYTES: usize = 64 << 20;
const TTL: Duration = Duration::from_secs(60 * 60);
/// Share of a result that counts as having been read back in full.
const FULL_READ: f64 = 0.7;

struct Entry {
    id: String,
    tool: String,
    value: Arc<Json>,
    bytes: usize,
    tokens: usize,
    read: usize,
    created: Instant,
}

pub struct Store {
    prefix: String,
    next: usize,
    entries: VecDeque<Entry>,
    bytes: usize,
    /// Per tool, how many of its latest results in a row were read back in full.
    full_reads: HashMap<String, usize>,
}

impl Store {
    pub fn new(name: &str) -> Store {
        let name: String = name.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
        Store {
            // A resumed conversation can hold ids from an earlier process, so ids differ per run.
            prefix: format!("{name}-{}", run_letters()),
            next: 1,
            entries: VecDeque::new(),
            bytes: 0,
            full_reads: HashMap::new(),
        }
    }

    pub fn next_id(&self) -> String {
        format!("{}{}", self.prefix, self.next)
    }

    /// Stores a value under `next_id()`. `bytes` is the size of its JSON text.
    pub fn insert(&mut self, tool: &str, value: Json, bytes: usize, tokens: usize) {
        let entry = Entry {
            id: self.next_id(),
            tool: tool.to_owned(),
            value: Arc::new(value),
            bytes,
            tokens,
            read: 0,
            created: Instant::now(),
        };
        self.next += 1;
        self.bytes += bytes;
        self.entries.push_back(entry);
        self.evict();
    }

    /// The value, and how many tokens of it were read so far.
    pub fn get(&mut self, id: &str) -> Option<(Arc<Json>, usize)> {
        self.evict();
        self.entries.iter().find(|e| e.id == id).map(|e| (e.value.clone(), e.read))
    }

    /// Records that `tokens` of a result were sent back to the model. Returns the tool it came from.
    pub fn record_read(&mut self, id: &str, tokens: usize) -> Option<String> {
        let e = self.entries.iter_mut().find(|e| e.id == id)?;
        let limit = e.tokens as f64 * FULL_READ;
        let before = e.read as f64;
        e.read += tokens;
        if before < limit && e.read as f64 >= limit {
            *self.full_reads.entry(e.tool.clone()).or_default() += 1;
        }
        Some(e.tool.clone())
    }

    /// Condensing costs more than it saves when the model keeps reading everything back.
    pub fn should_condense(&mut self, tool: &str) -> bool {
        let streak = self.full_reads.get(tool).copied().unwrap_or(0);
        if streak >= 2 {
            return false;
        }
        let latest = self.entries.iter().rev().find(|e| e.tool == tool);
        if latest.is_some_and(|e| (e.read as f64) < e.tokens as f64 * FULL_READ) {
            self.full_reads.remove(tool);
        }
        true
    }

    fn evict(&mut self) {
        while let Some(e) = self.entries.front() {
            // The newest entry stays even if it alone is over the limit: its id was just handed out.
            let over = self.bytes > MAX_BYTES && self.entries.len() > 1;
            if !over && e.created.elapsed() < TTL {
                break;
            }
            self.bytes -= e.bytes;
            self.entries.pop_front();
        }
    }
}

fn run_letters() -> String {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let mut n = nanos / 1000 + u128::from(std::process::id()) * 7919;
    let mut s = String::new();
    for _ in 0..3 {
        s.push(char::from(b'a' + (n % 26) as u8));
        n /= 26;
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put(s: &mut Store, tool: &str, bytes: usize) -> String {
        let id = s.next_id();
        s.insert(tool, Json::Null, bytes, 100);
        id
    }

    #[test]
    fn evicts_oldest_when_full() {
        let mut s = Store::new("a b");
        let (a, b) = (put(&mut s, "t", MAX_BYTES / 2), put(&mut s, "t", MAX_BYTES / 2));
        assert!(a.starts_with("a_b-") && a != b);
        assert!(s.get(&a).is_some());
        let c = put(&mut s, "t", MAX_BYTES * 2);
        assert!(s.get(&a).is_none() && s.get(&b).is_none() && s.get(&c).is_some());
    }

    #[test]
    fn stops_after_two_full_reads_in_a_row() {
        let mut s = Store::new("s");
        for expected in [true, true, false] {
            assert_eq!(s.should_condense("t"), expected);
            let id = put(&mut s, "t", 1);
            s.record_read(&id, 40);
            s.record_read(&id, 40);
            s.record_read(&id, 40);
        }
        assert!(s.should_condense("other"));

        let mut s = Store::new("s");
        for read in [90, 0, 90] {
            assert!(s.should_condense("t"));
            let id = put(&mut s, "t", 1);
            s.record_read(&id, read);
        }
        assert!(s.should_condense("t"));
    }
}
