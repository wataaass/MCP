//! The client's side of the proxy, shared by every way to reach a server.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use super::filter::{Filter, FromClient};
use crate::stats::Recorder;

/// How long to wait for work in flight when shutting down.
pub const GRACE: Duration = Duration::from_secs(3);

pub struct Relay {
    filter: Mutex<Filter>,
    stats: Mutex<Option<Recorder>>,
    to_client: mpsc::Sender<Vec<u8>>,
}

impl Relay {
    /// Also starts the task that writes to the client.
    pub fn start(filter: Filter, stats: Option<Recorder>) -> (Arc<Relay>, JoinHandle<()>) {
        let (to_client, outbox) = mpsc::channel(64);
        let writer = tokio::spawn(write_lines(tokio::io::stdout(), outbox));
        (Arc::new(Relay { filter: Mutex::new(filter), stats: Mutex::new(stats), to_client }), writer)
    }

    /// The next line that is meant for the server. Lines that are not are dealt with here.
    pub async fn next_line(&self, input: &mut (impl AsyncBufReadExt + Unpin)) -> Option<Vec<u8>> {
        while let Some(line) = read_line(input).await {
            match self.with(|f| f.from_client(&line)) {
                FromClient::Forward => return Some(line),
                FromClient::Send(s) => return Some(format!("{s}\n").into_bytes()),
                FromClient::Reply(s) => self.send(s.into_bytes()).await?,
                FromClient::Drop => {}
            }
        }
        None
    }

    /// Passes on a line from the server. Returns `None` once the client is gone.
    pub async fn deliver(&self, line: Vec<u8>) -> Option<()> {
        let new = std::str::from_utf8(&line).ok().and_then(|s| self.with(|f| f.from_server(s)));
        self.send(new.map_or(line, String::into_bytes)).await
    }

    /// Waits until the client has everything. Other holders of the relay must be gone or going.
    pub async fn finish(self: Arc<Relay>, writer: JoinHandle<()>) {
        let stats = self.stats.lock().expect("never poisoned").take();
        drop(self); // the writer stops when nothing can send any more
        let _ = tokio::time::timeout(GRACE, writer).await;
        if let Some(stats) = stats {
            stats.finish();
        }
    }

    async fn send(&self, mut line: Vec<u8>) -> Option<()> {
        if line.last() != Some(&b'\n') {
            line.push(b'\n');
        }
        self.to_client.send(line).await.ok()
    }

    /// Runs one step of the filter and passes on what it reports.
    fn with<T>(&self, step: impl FnOnce(&mut Filter) -> T) -> T {
        let (out, events, warnings) = {
            let mut filter = self.filter.lock().expect("filter does not panic");
            (step(&mut filter), filter.take_events(), filter.take_warnings())
        };
        for w in warnings {
            eprintln!("resultlens: warning: {w}");
        }
        if let Some(stats) = self.stats.lock().expect("never poisoned").as_ref() {
            events.into_iter().for_each(|e| stats.record(e));
        }
        out
    }
}

pub async fn read_line(r: &mut (impl AsyncBufReadExt + Unpin)) -> Option<Vec<u8>> {
    let mut line = Vec::new();
    match r.read_until(b'\n', &mut line).await {
        Ok(n) if n > 0 => Some(line),
        _ => None,
    }
}

async fn write_lines(mut out: impl AsyncWrite + Unpin, mut lines: mpsc::Receiver<Vec<u8>>) {
    while let Some(line) = lines.recv().await {
        if out.write_all(&line).await.is_err() || out.flush().await.is_err() {
            return;
        }
    }
}

#[cfg(unix)]
pub async fn stop_signal() {
    use tokio::signal::unix::{SignalKind, signal};
    let (Ok(mut term), Ok(mut int)) = (signal(SignalKind::terminate()), signal(SignalKind::interrupt()))
    else {
        return std::future::pending().await;
    };
    tokio::select! { _ = term.recv() => {}, _ = int.recv() => {} }
}

#[cfg(windows)]
pub async fn stop_signal() {
    if tokio::signal::ctrl_c().await.is_err() {
        std::future::pending().await
    }
}
