use std::ffi::OsString;
use std::path::PathBuf;

use anyhow::Result;
use clap::{Args, Parser, Subcommand};
use resultlens::config::{Config, state_dir};
use resultlens::proxy::filter::Filter;
use resultlens::proxy::wrap;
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
    /// Run one stdio MCP server behind the proxy
    ///
    /// Example: resultlens wrap --name github -- npx -y some-mcp-server
    Wrap(Wrap),
    /// Show how many tokens were saved, per tool
    Stats {
        /// Only count the last N days
        #[arg(long, value_name = "N")]
        days: Option<u64>,
    },
}

#[derive(Args)]
struct Wrap {
    /// Server name as in your MCP client; policy rules and result ids use it
    #[arg(long)]
    name: String,
    /// Condense results above this many tokens (estimated) [default: 4000]
    #[arg(long, value_name = "TOKENS")]
    threshold: Option<usize>,
    /// Block every tool that the server does not mark as read-only
    #[arg(long)]
    read_only: bool,
    /// Do not record token counts
    #[arg(long)]
    no_stats: bool,
    /// Settings file [default: config.toml in the resultlens config folder]
    #[arg(long, value_name = "FILE")]
    config: Option<PathBuf>,
    /// Server command and its arguments
    #[arg(last = true, required = true)]
    server: Vec<OsString>,
}

#[tokio::main]
async fn main() {
    let result = match Cli::parse().command {
        Command::Wrap(args) => run_wrap(args).await,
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

async fn run_wrap(args: Wrap) -> Result<i32> {
    let mut config = Config::load(args.config.as_deref())?;
    config.threshold_tokens = args.threshold.unwrap_or(config.threshold_tokens);
    config.policy.read_only |= args.read_only;
    config.stats &= !args.no_stats;
    // Statistics are a convenience: without them the proxy still has to work.
    let recorder = config
        .stats
        .then(|| state_dir().and_then(|d| Recorder::start(&d, &args.name)))
        .and_then(|r| r.inspect_err(|e| eprintln!("resultlens: warning: no statistics: {e:#}")).ok());
    config.stats = recorder.is_some();

    let mut server = args.server.into_iter();
    let program = server.next().expect("clap requires at least one value");
    wrap::run(program, server.collect(), Filter::new(&args.name, config), recorder).await
}
