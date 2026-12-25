use std::ffi::OsString;
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use clap::{Args, Parser, Subcommand};
use reqwest::Url;
use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderName, HeaderValue};
use resultlens::clients::{self, Client, Request};
use resultlens::config::{Config, state_dir};
use resultlens::proxy::filter::Filter;
use resultlens::proxy::{http, wrap};
use resultlens::stats::{self, Recorder};

/// Condenses large MCP tool results on your machine and lets the model read back what it needs.
#[derive(Parser)]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run one MCP server behind the proxy
    ///
    /// Local:  resultlens wrap --name files -- npx -y some-mcp-server
    /// Remote: resultlens wrap --name github --url https://example.com/mcp --bearer-env GITHUB_TOKEN
    #[command(verbatim_doc_comment)]
    Wrap(Box<Wrap>),
    /// Put the proxy in front of the servers that your AI clients already use
    ///
    /// Only shows what it would do, unless you add --apply.
    Import {
        /// Do it
        #[arg(long)]
        apply: bool,
        /// Wrap with --lazy, for clients that send every tool definition to the model. Permissions of
        /// the client for single tools no longer apply then
        #[arg(long)]
        lazy: bool,
        #[command(flatten)]
        which: Which,
    },
    /// Take the proxy out of the configuration of your AI clients
    Undo {
        /// Only show what would be done
        #[arg(long)]
        dry_run: bool,
        #[command(flatten)]
        which: Which,
    },
    /// Show how many tokens were saved, per tool
    Stats {
        /// Only count the last N days
        #[arg(long, value_name = "N")]
        days: Option<u64>,
    },
}

#[derive(Args)]
struct Which {
    /// Only these servers
    names: Vec<String>,
    /// Only this client; repeatable [default: all that are found]
    #[arg(long, value_enum)]
    client: Vec<Client>,
    /// Another configuration file, such as a project's .mcp.json; repeatable
    #[arg(long, value_name = "FILE")]
    file: Vec<PathBuf>,
}

#[derive(Args)]
struct Wrap {
    /// Server name as in your MCP client; policy rules and result ids use it
    #[arg(long)]
    name: String,
    /// Condense results above this many tokens (estimated) [default: 10000]
    #[arg(long, value_name = "TOKENS")]
    threshold: Option<usize>,
    /// Block every tool that the server does not mark as read-only
    #[arg(long)]
    read_only: bool,
    /// Show the model a list of tool names instead of every definition, for clients that load all
    /// tools at once. Servers with few tools stay as they are
    #[arg(long)]
    lazy: bool,
    /// Do not record token counts
    #[arg(long)]
    no_stats: bool,
    /// Settings file [default: config.toml in the resultlens config folder]
    #[arg(long, value_name = "FILE")]
    config: Option<PathBuf>,
    /// Use a remote server (Streamable HTTP) instead of a command
    #[arg(long, value_name = "URL", group = "remote", conflicts_with = "server")]
    url: Option<Url>,
    /// Environment variable with the URL, if that contains a key
    #[arg(long, value_name = "VAR", group = "remote", conflicts_with = "server")]
    url_env: Option<String>,
    /// Environment variable with the token for the remote server
    #[arg(long, value_name = "VAR", requires = "remote")]
    bearer_env: Option<String>,
    /// Header for the remote server, with its value in an environment variable; repeatable
    #[arg(long, value_name = "NAME=VAR", requires = "remote")]
    header_env: Vec<String>,
    /// Header for the remote server; repeatable. Other programs can see the value, so use
    /// --header-env for secrets
    #[arg(long, value_name = "NAME: VALUE", requires = "remote")]
    header: Vec<String>,
    /// Server command and its arguments
    #[arg(last = true, required_unless_present = "remote")]
    server: Vec<OsString>,
}

#[tokio::main]
async fn main() {
    let result = match Cli::parse().command {
        Command::Wrap(args) => run_wrap(*args).await,
        Command::Import { apply, lazy, which } => change(which, false, apply, lazy).await,
        Command::Undo { dry_run, which } => change(which, true, !dry_run, false).await,
        Command::Stats { days } => state_dir().and_then(|d| stats::report(&d, days)).map(|text| {
            print!("{text}");
            0
        }),
    };
    let code = result.unwrap_or_else(|e| {
        eprintln!("resultlens: {e:#}");
        1
    });
    // Reading stdin blocks a runtime thread, so a normal return would wait for more input.
    std::process::exit(code);
}

async fn change(which: Which, undo: bool, apply: bool, lazy: bool) -> Result<i32> {
    // Clients started from the desktop often do not know the PATH of a terminal.
    let exe = std::env::current_exe().context("cannot find the path of resultlens")?;
    let exe = exe.into_os_string().into_string().ok().context("the path of resultlens is not UTF-8")?;
    let state_dir = state_dir()?;
    let request = Request {
        clients: which.client,
        files: which.file,
        names: which.names,
        undo,
        lazy,
        apply,
        exe,
        state_dir,
    };
    Ok(if clients::run(&request).await? { 0 } else { 1 })
}

fn secret(var: &str) -> Result<String> {
    match std::env::var(var) {
        Ok(v) if !v.trim().is_empty() => Ok(v),
        _ => bail!("the environment variable {var} is not set"),
    }
}

/// The headers for a remote server.
fn headers(args: &Wrap, url: &Url) -> Result<HeaderMap> {
    let mut headers = HeaderMap::new();
    let mut add = |name: &str, value: String, secret: bool| {
        let name = HeaderName::try_from(name.trim()).with_context(|| format!("bad header name {name:?}"))?;
        // The value is not shown, as it can be secret.
        let mut value =
            HeaderValue::try_from(value.trim()).with_context(|| format!("bad value for {name}"))?;
        value.set_sensitive(secret);
        headers.insert(name, value);
        anyhow::Ok(())
    };
    for h in &args.header {
        let (name, value) = h.split_once(':').context("--header needs the form \"Name: value\"")?;
        if name.trim().eq_ignore_ascii_case(AUTHORIZATION.as_str()) {
            bail!("--header would show your token to other programs; use --bearer-env or --header-env");
        }
        add(name, value.to_owned(), false)?;
    }
    for h in &args.header_env {
        let (name, var) = h.split_once('=').context("--header-env needs the form NAME=VAR")?;
        add(name, secret(var)?, true)?;
    }
    if let Some(var) = &args.bearer_env {
        add(AUTHORIZATION.as_str(), format!("Bearer {}", secret(var)?.trim()), true)?;
    }
    let local = url.host_str().is_some_and(|h| matches!(h, "localhost" | "127.0.0.1" | "[::1]"));
    if url.scheme() == "http" && !local && headers.values().any(HeaderValue::is_sensitive) {
        eprintln!("resultlens: warning: your token is sent without encryption; use https if you can");
    }
    Ok(headers)
}

async fn run_wrap(args: Wrap) -> Result<i32> {
    let url = match &args.url_env {
        Some(var) => Some(secret(var)?.trim().parse().with_context(|| format!("{var} is not a URL"))?),
        None => args.url.clone(),
    };
    let remote = url.as_ref().map(|url: &Url| {
        if !matches!(url.scheme(), "http" | "https") {
            bail!("--url must start with https:// or http://");
        }
        Ok((url.clone(), headers(&args, url)?))
    });
    let remote = remote.transpose()?;
    let mut config = Config::load(args.config.as_deref())?;
    config.threshold_tokens = args.threshold.unwrap_or(config.threshold_tokens);
    config.policy.read_only |= args.read_only;
    config.lazy |= args.lazy;
    config.stats &= !args.no_stats;
    // Statistics are a convenience: without them the proxy still has to work.
    let recorder = config
        .stats
        .then(|| state_dir().and_then(|d| Recorder::start(&d, &args.name)))
        .and_then(|r| r.inspect_err(|e| eprintln!("resultlens: warning: no statistics: {e:#}")).ok());
    config.stats = recorder.is_some();

    let filter = Filter::new(&args.name, config);
    if let Some((url, headers)) = remote {
        return http::run(url, headers, filter, recorder).await;
    }
    let mut server = args.server.into_iter();
    let program = server.next().expect("clap requires at least one value");
    wrap::run(program, server.collect(), filter, recorder).await
}
