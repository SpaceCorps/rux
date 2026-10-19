mod cache;
mod toolchain;

use anyhow::Result;
use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(name = "rux", version, about = "One CLI for Rust: toolchains, shared cache, agent-friendly commands")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Install a toolchain (e.g. stable, 1.85.0, nightly)
    Install { version: String },
    /// Pin a toolchain for the current project (writes rust-toolchain.toml)
    Use { version: String },
    /// Show toolchains, cache and per-project target dirs
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Evict least-recently-used cache entries to stay under a size budget
    Gc {
        /// Size budget, e.g. 40GB, 500MB
        #[arg(long, default_value = "40GB")]
        max: String,
        #[arg(long)]
        dry_run: bool,
    },
    /// Find `target/` directories under a path and report their size
    Scan {
        path: std::path::PathBuf,
        #[arg(long)]
        json: bool,
    },
}

fn main() -> Result<()> {
    match Cli::parse().command {
        Command::Install { version } => toolchain::install(&version),
        Command::Use { version } => toolchain::pin(&version),
        Command::Status { json } => cache::status(json),
        Command::Gc { max, dry_run } => cache::gc(&max, dry_run),
        Command::Scan { path, json } => cache::scan(&path, json),
    }
}
