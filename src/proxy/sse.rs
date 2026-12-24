//! Reads server-sent events from chunks of bytes.

use std::time::Duration;

#[derive(Default)]
pub struct Sse {
    buf: Vec<u8>,
    /// Start of the current line, and how far it has been searched for its end.
    line: usize,
    seen: usize,
    /// The last chunk ended in "\r", so a "\n" at the start of the next one belongs to it.
    after_cr: bool,
    data: Vec<u8>,
    has_data: bool,
    other: bool,
    id: Option<String>,
    /// Where to resume, if the server said so.
    pub last_id: Option<String>,
    /// How long the server wants us to wait before reconnecting.
    pub retry: Option<Duration>,
}

impl Sse {
    pub fn push(&mut self, mut chunk: &[u8]) {
        if !chunk.is_empty() && std::mem::take(&mut self.after_cr) {
            chunk = chunk.strip_prefix(b"\n").unwrap_or(chunk);
        }
        self.buf.drain(..self.line);
        self.seen -= self.line;
        self.line = 0;
        self.buf.extend_from_slice(chunk);
    }

    /// Bytes held for a message that is not complete yet.
    pub fn held(&self) -> usize {
        self.buf.len() - self.line + self.data.len()
    }

    /// Forgets an incomplete event, for use before reading a new connection.
    pub fn restart(&mut self) {
        *self = Sse { last_id: self.last_id.take(), retry: self.retry, ..Sse::default() };
    }

    /// The data of the next complete message.
    pub fn next(&mut self) -> Option<Vec<u8>> {
        loop {
            let end = self.seen + self.buf[self.seen..].iter().position(|b| matches!(b, b'\n' | b'\r'))?;
            self.seen = end;
            let mut after = end + 1;
            if self.buf[end] == b'\r' {
                match self.buf.get(after) {
                    Some(b'\n') => after += 1,
                    Some(_) => {}
                    None => self.after_cr = true,
                }
            }
            let line = std::mem::replace(&mut self.line, after)..end;
            self.seen = after;
            if !line.is_empty() {
                self.field(line);
                continue;
            }
            if let Some(id) = self.id.take() {
                self.last_id = Some(id).filter(|id| !id.is_empty());
            }
            let data = std::mem::take(&mut self.data);
            let has_data = std::mem::take(&mut self.has_data);
            let other = std::mem::take(&mut self.other);
            // Some servers send an empty message first, only to announce an id.
            if has_data && !other && !data.is_empty() {
                return Some(data);
            }
        }
    }

    fn field(&mut self, line: std::ops::Range<usize>) {
        let line = &self.buf[line];
        let line = line.strip_prefix(b"\xef\xbb\xbf").unwrap_or(line);
        let colon = line.iter().position(|b| *b == b':').unwrap_or(line.len());
        let value = line.get(colon + 1..).unwrap_or_default();
        let value = value.strip_prefix(b" ").unwrap_or(value);
        let text = || std::str::from_utf8(value).ok();
        match &line[..colon] {
            b"data" => {
                if self.has_data {
                    self.data.push(b'\n');
                }
                self.has_data = true;
                self.data.extend_from_slice(value);
            }
            b"id" => self.id = text().filter(|t| !t.contains('\0')).map(str::to_owned),
            b"event" => self.other = !matches!(value, b"" | b"message"),
            b"retry" => {
                self.retry = text().and_then(|t| t.parse().ok()).map(Duration::from_millis).or(self.retry);
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STREAM: &str = "\u{feff}: hello\n\nid: 1\nretry: 20\ndata:\n\nevent: message\ndata: {\"a\":\ndata: \"é\"}\nid: 2\n\n\
                          event: ping\ndata: x\n\ndata:y\n\ndata: cut";

    #[test]
    fn reads_events_however_they_are_split() {
        for newline in ["\n", "\r\n", "\r"] {
            let text = STREAM.replace('\n', newline);
            for size in [1, 2, 3, 7, 1000] {
                let mut sse = Sse::default();
                let mut out = Vec::new();
                for chunk in text.as_bytes().chunks(size) {
                    sse.push(chunk);
                    while let Some(m) = sse.next() {
                        out.push(String::from_utf8(m).unwrap());
                    }
                }
                assert_eq!(out, ["{\"a\":\n\"é\"}", "y"], "{newline:?} {size}");
                assert_eq!(sse.last_id.as_deref(), Some("2"));
                assert_eq!(sse.retry, Some(Duration::from_millis(20)));
                assert!(sse.held() > 0);
                sse.restart();
                assert!(sse.held() == 0 && sse.last_id.is_some());
            }
        }
    }
}
