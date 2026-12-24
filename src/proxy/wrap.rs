//! Runs one stdio MCP server and relays its messages line by line.

use std::ffi::OsString;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use process_wrap::tokio::{CommandWrap, KillOnDrop};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};

use super::filter::Filter;
use super::relay::{GRACE, Relay, read_line, stop_signal};
use crate::stats::Recorder;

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

    let (relay, writer) = Relay::start(filter, stats);
    let mut up = tokio::spawn(client_to_server(child_in, relay.clone()));
    let mut down = tokio::spawn(server_to_client(child_out, relay.clone()));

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
    relay.finish(writer).await;
    Ok(match status {
        Some(Ok(s)) if server_ended => s.code().unwrap_or(1),
        _ => 0,
    })
}

async fn client_to_server(mut server: impl AsyncWrite + Unpin, relay: Arc<Relay>) {
    let mut input = BufReader::new(tokio::io::stdin());
    while let Some(line) = relay.next_line(&mut input).await {
        if server.write_all(&line).await.is_err() || server.flush().await.is_err() {
            return;
        }
    }
}

async fn server_to_client(server: impl AsyncRead + Unpin, relay: Arc<Relay>) {
    let mut output = BufReader::new(server);
    while let Some(line) = read_line(&mut output).await {
        if relay.deliver(line).await.is_none() {
            return;
        }
    }
}
