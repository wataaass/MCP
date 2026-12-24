//! Runs one stdio MCP server and relays its messages line by line.

use std::ffi::OsString;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result};
use process_wrap::tokio::{CommandWrap, KillOnDrop};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

use super::filter::{Filter, FromClient};
use crate::stats::Recorder;

/// How long the server may take to exit after its input closes.
const GRACE: Duration = Duration::from_secs(3);
/// How long to keep relaying output once the server has exited.
const DRAIN: Duration = Duration::from_millis(500);

/// Returns the exit code to use.
pub async fn run(
    program: OsString,
    args: Vec<OsString>,
    filter: Filter,
    stats: Option<Recorder>,
) -> Result<i32> {
    // On Windows this also finds `npx.cmd` and the like, which plain spawning does not.
    let path =
        which::which(&program).with_context(|| format!("cannot find the MCP server command {program:?}"))?;
    let mut cmd = CommandWrap::with_new(path, |c| {
        c.args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit());
    });
    cmd.wrap(KillOnDrop);
    #[cfg(unix)]
    cmd.wrap(process_wrap::tokio::ProcessGroup::leader());
    #[cfg(windows)]
    cmd.wrap(process_wrap::tokio::JobObject);
    let mut child =
        cmd.spawn().with_context(|| format!("cannot start the MCP server command {program:?}"))?;
    let child_in = child.stdin().take().context("server has no stdin")?;
    let child_out = child.stdout().take().context("server has no stdout")?;

    let shared = Arc::new(Shared { filter: Mutex::new(filter), stats: Mutex::new(stats) });
    let (to_client, outbox) = mpsc::channel(64);
    let writer = tokio::spawn(write_lines(tokio::io::stdout(), outbox));
    let mut up = tokio::spawn(client_to_server(child_in, shared.clone(), to_client.clone()));
    let mut down = tokio::spawn(server_to_client(child_out, shared.clone(), to_client));

    let mut server = child.inner_mut().wait(); // the outer `wait` also waits for descendants
    let mut status = None;
    let mut drained = false;
    let server_ended = tokio::select! {
        _ = &mut up => false, // the client closed our input, which closes the server's
        _ = &mut down => { drained = true; true }
        s = &mut server => { status = Some(s); true }
        () = stop_signal() => false,
    };
    if !server_ended {
        // Close the server's input, then let it finish answers that are still in flight.
        up.abort();
    }
    if status.is_none() {
        status = tokio::time::timeout(GRACE, &mut server).await.ok();
    }
    drop(server);
    // A descendant can hold the output open after the server is gone, so do not wait for its end.
    if !drained {
        let _ = tokio::time::timeout(DRAIN, &mut down).await;
    }
    // Ends the server if it is still there, and its descendants.
    let _ = child.start_kill();
    up.abort();
    down.abort();
    let _ = tokio::time::timeout(GRACE, writer).await;
    if let Some(stats) = shared.stats.lock().expect("never poisoned").take() {
        stats.finish();
    }
    Ok(match status {
        Some(Ok(s)) if server_ended => s.code().unwrap_or(1),
        _ => 0,
    })
}

struct Shared {
    filter: Mutex<Filter>,
    stats: Mutex<Option<Recorder>>,
}

impl Shared {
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

async fn client_to_server(
    mut server: impl AsyncWrite + Unpin,
    shared: Arc<Shared>,
    to_client: mpsc::Sender<Vec<u8>>,
) {
    let mut input = BufReader::new(tokio::io::stdin());
    while let Some(line) = read_line(&mut input).await {
        match shared.with(|f| f.from_client(&line)) {
            FromClient::Drop => {}
            FromClient::Reply(s) => {
                if to_client.send((s + "\n").into_bytes()).await.is_err() {
                    return;
                }
            }
            FromClient::Forward => {
                if server.write_all(&line).await.is_err() || server.flush().await.is_err() {
                    return;
                }
            }
        }
    }
}

async fn server_to_client(
    server: impl AsyncRead + Unpin,
    shared: Arc<Shared>,
    to_client: mpsc::Sender<Vec<u8>>,
) {
    let mut output = BufReader::new(server);
    while let Some(line) = read_line(&mut output).await {
        let new = std::str::from_utf8(&line).ok().and_then(|s| shared.with(|f| f.from_server(s)));
        if to_client.send(new.map_or(line, |s| (s + "\n").into_bytes())).await.is_err() {
            return;
        }
    }
}

async fn read_line(r: &mut (impl AsyncBufReadExt + Unpin)) -> Option<Vec<u8>> {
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
async fn stop_signal() {
    use tokio::signal::unix::{SignalKind, signal};
    let (Ok(mut term), Ok(mut int)) = (signal(SignalKind::terminate()), signal(SignalKind::interrupt()))
    else {
        return std::future::pending().await;
    };
    tokio::select! { _ = term.recv() => {}, _ = int.recv() => {} }
}

#[cfg(windows)]
async fn stop_signal() {
    if tokio::signal::ctrl_c().await.is_err() {
        std::future::pending().await
    }
}
