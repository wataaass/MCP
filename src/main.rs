use std::ffi::OsString;

use clap::{Parser, Subcommand};
use resultlens::proxy::filter::{DEFAULT_THRESHOLD, Filter};
use resultlens::proxy::wrap;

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
    Wrap {
        /// Short server name, used in result ids
        #[arg(long, default_value = "result")]
        name: String,
        /// Condense results above this many tokens (estimated)
        #[arg(long, default_value_t = DEFAULT_THRESHOLD, value_name = "TOKENS")]
        threshold: usize,
        /// Server command and its arguments
        #[arg(last = true, required = true)]
        server: Vec<OsString>,
    },
}

#[tokio::main]
async fn main() {
    let Command::Wrap { name, threshold, server } = Cli::parse().command;
    let mut server = server.into_iter();
    let program = server.next().expect("clap requires at least one value");
    let code = match wrap::run(program, server.collect(), Filter::new(&name, threshold)).await {
        Ok(code) => code,
        Err(e) => {
            eprintln!("resultlens: {e:#}");
            1
        }
    };
    // Reading stdin blocks a runtime thread, so a normal return would wait for more input.
    std::process::exit(code);
}
