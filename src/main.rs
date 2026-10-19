mod cache;
mod config;
mod dev;
mod mcp;
mod project;
mod runner;
mod toolchain;

use anyhow::{bail, Context, Result};
use clap::{CommandFactory, Parser, Subcommand};
use config::{human, Config};
use runner::{Ctx, Mode, Report};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

#[derive(Parser)]
#[command(
    name = "rux",
    version,
    about = "The unified toolchain for Rust: toolchains, a size-capped build store, and agent-friendly commands",
    long_about = None,
    arg_required_else_help = true
)]
struct Cli {
    /// Machine-readable output (structured diagnostics) where supported
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Install a toolchain (stable, beta, nightly, 1.85.0, nightly-2026-01-01). No argument: the project's toolchain
    Install { version: Option<String> },
    /// Pin a toolchain for this project (writes rust-toolchain.toml)
    Use { version: String },
    /// Set the global default toolchain
    Default { version: String },
    /// List installed toolchains
    List,
    /// Remove an installed toolchain
    Uninstall { version: String },
    /// Print the path of a tool in the resolved toolchain
    Which {
        #[arg(default_value = "rustc")]
        tool: String,
    },
    /// Print shell exports (PATH, CARGO_TARGET_DIR) for the resolved toolchain: eval "$(rux env)"
    Env,

    /// Watch sources and re-run `cargo check` on every change
    Dev {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Format check + clippy in one pass/fail summary
    Check {
        /// Apply rustfmt and clippy fixes
        #[arg(long)]
        fix: bool,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// cargo build
    Build {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// cargo run
    Run {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Run tests (cargo-nextest if installed, else cargo test)
    Test {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// cargo clippy
    Lint {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// cargo fmt
    Fmt {
        /// Only check, do not rewrite files
        #[arg(long)]
        check: bool,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// cargo add
    Add {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// cargo remove
    Remove {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// cargo new
    New {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Pass any arguments straight to cargo
    Cargo {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Run any command inside the resolved toolchain environment
    Exec {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, required = true)]
        command: Vec<String>,
    },
    /// Delete this project's build output from the rux store
    Clean,

    /// Show toolchains, build output and the size budget
    Status,
    /// Evict least-recently-used build output to stay under the size budget
    Gc {
        /// Budget, e.g. 40GB (default: max_cache from config)
        #[arg(long)]
        max: Option<String>,
        #[arg(long)]
        dry_run: bool,
        /// Also remove toolchains unused for 60 days
        #[arg(long)]
        toolchains: bool,
        /// Quiet, rate-limited mode used after builds
        #[arg(long, hide = true)]
        auto: bool,
    },
    /// Find cargo target/ directories under a path (read-only unless --delete --yes)
    Scan {
        path: PathBuf,
        #[arg(long)]
        delete: bool,
        #[arg(long)]
        yes: bool,
    },
    /// Check your setup
    Doctor,
    /// Run the MCP server (stdio) for AI agents
    Mcp,
    /// Print shell completions
    Completions { shell: clap_complete::Shell },
}

fn main() -> ExitCode {
    match run() {
        Ok(code) => ExitCode::from(code),
        Err(e) => {
            eprintln!("rux: {e:#}");
            ExitCode::from(2)
        }
    }
}

fn exit_code(ok: bool) -> u8 {
    if ok {
        0
    } else {
        1
    }
}

fn cwd() -> Result<PathBuf> {
    std::env::current_dir().context("cannot determine current directory")
}

/// Run a report-producing command in human or JSON mode.
fn report(cli_json: bool, ctx: &Ctx, f: impl Fn(&Ctx, Mode) -> Result<Report>) -> Result<u8> {
    if cli_json {
        let r = f(ctx, Mode::Quiet)?;
        println!("{}", serde_json::to_string_pretty(&r)?);
        runner::spawn_background_gc();
        return Ok(exit_code(r.ok));
    }
    let r = f(ctx, Mode::Human)?;
    eprintln!();
    r.print_summary();
    runner::spawn_background_gc();
    Ok(exit_code(r.ok))
}

fn cargo_inherit(ctx: &Ctx, args: &[String]) -> Result<u8> {
    let status = ctx
        .command("cargo")
        .args(args)
        .status()
        .context("failed to start cargo")?;
    Ok(status.code().unwrap_or(1).clamp(0, 255) as u8)
}

fn cargo_sub(ctx: &Ctx, sub: &str, args: &[String]) -> Result<u8> {
    let mut v = vec![sub.to_string()];
    v.extend(args.iter().cloned());
    cargo_inherit(ctx, &v)
}

fn run() -> Result<u8> {
    let cli = Cli::parse();
    let cfg = Config::load()?;
    let json = cli.json;

    match cli.command {
        Command::Install { version } => {
            let spec = match version {
                Some(v) => v,
                None => toolchain::choose(&cfg, &cwd()?)?.spec,
            };
            toolchain::install(&cfg, &spec)?;
            Ok(0)
        }
        Command::Use { version } => {
            let spec = toolchain::normalize(&version)?;
            toolchain::install(&cfg, &spec)?;
            let dir = project::workspace_root(&cwd()?).unwrap_or(cwd()?);
            write_toolchain_file(&dir, &spec)?;
            println!(
                "pinned {spec} in {}",
                dir.join("rust-toolchain.toml").display()
            );
            Ok(0)
        }
        Command::Default { version } => {
            toolchain::set_global_default(&cfg, &version)?;
            Ok(0)
        }
        Command::List => {
            let default = toolchain::global_default(&cfg);
            let list = toolchain::list(&cfg);
            if json {
                let v: Vec<_> = list
                    .iter()
                    .map(|e| serde_json::json!({"name": e.spec, "version": e.info.as_ref().map(|i| i.version.clone()), "default": Some(&e.spec) == default.as_ref()}))
                    .collect();
                println!("{}", serde_json::to_string_pretty(&v)?);
            } else if list.is_empty() {
                println!("no toolchains installed; run `rux install stable`");
            }
            if !json {
                for e in list {
                    let mark = if Some(&e.spec) == default.as_ref() {
                        " (default)"
                    } else {
                        ""
                    };
                    println!(
                        "{:<22} {}{mark}",
                        e.spec,
                        e.info.map(|i| i.version).unwrap_or_default()
                    );
                }
            }
            Ok(0)
        }
        Command::Uninstall { version } => {
            toolchain::uninstall(&cfg, &version)?;
            Ok(0)
        }
        Command::Which { tool } => {
            let tc = toolchain::resolve(&cfg, &cwd()?)?;
            let p = tc.tool(&tool);
            if !p.is_file() {
                bail!(
                    "{tool} is not part of toolchain {} ({} not found)",
                    tc.spec,
                    p.display()
                );
            }
            println!("{}", p.display());
            Ok(0)
        }
        Command::Env => {
            let ctx = Ctx::new(&cfg, &cwd()?)?;
            println!("export PATH=\"{}:$PATH\"", ctx.tc.bin().display());
            if let Some(t) = &ctx.target {
                println!("export CARGO_TARGET_DIR=\"{}\"", t.display());
            }
            Ok(0)
        }

        Command::Dev { args } => {
            let ctx = Ctx::new(&cfg, &cwd()?)?;
            dev::run(&ctx, &args).map(|c| c as u8)
        }
        Command::Check { fix, args } => {
            let ctx = Ctx::new(&cfg, &cwd()?)?;
            report(json, &ctx, |c, m| runner::check(c, fix, &args, m))
        }
        Command::Build { args } => {
            let ctx = Ctx::new(&cfg, &cwd()?)?;
            report(json, &ctx, |c, m| runner::build(c, &args, m))
        }
        Command::Lint { args } => {
            let ctx = Ctx::new(&cfg, &cwd()?)?;
            report(json, &ctx, |c, m| runner::lint(c, &args, m))
        }
        Command::Fmt { check, args } => {
            let ctx = Ctx::new(&cfg, &cwd()?)?;
            report(json, &ctx, |c, m| runner::fmt(c, check, &args, m))
        }
        Command::Test { args } => {
            let ctx = Ctx::new(&cfg, &cwd()?)?;
            report(json, &ctx, |c, m| runner::test(c, &args, m))
        }
        Command::Run { args } => {
            let ctx = Ctx::new(&cfg, &cwd()?)?;
            ctx.need_project()?;
            let code = cargo_sub(&ctx, "run", &args)?;
            runner::spawn_background_gc();
            Ok(code)
        }
        Command::Add { args } => cargo_sub(&Ctx::new(&cfg, &cwd()?)?, "add", &args),
        Command::Remove { args } => cargo_sub(&Ctx::new(&cfg, &cwd()?)?, "remove", &args),
        Command::New { args } => cargo_sub(&Ctx::new(&cfg, &cwd()?)?, "new", &args),
        Command::Cargo { args } => cargo_inherit(&Ctx::new(&cfg, &cwd()?)?, &args),
        Command::Exec { command } => {
            let ctx = Ctx::new(&cfg, &cwd()?)?;
            let (prog, rest) = command.split_first().context("no command given")?;
            let status = ctx
                .command(prog)
                .args(rest)
                .status()
                .with_context(|| format!("failed to start {prog}"))?;
            Ok(status.code().unwrap_or(1).clamp(0, 255) as u8)
        }
        Command::Clean => {
            cache::clean(&cfg, &cwd()?)?;
            Ok(0)
        }

        Command::Status => {
            cache::status(&cfg, json)?;
            Ok(0)
        }
        Command::Gc {
            max,
            dry_run,
            toolchains,
            auto,
        } => {
            let opts = cache::GcOptions {
                max,
                dry_run,
                toolchains,
                auto,
                quiet: auto || json,
            };
            let r = cache::gc(&cfg, &opts)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&r)?);
            }
            Ok(0)
        }
        Command::Scan { path, delete, yes } => {
            cache::scan(&path, json, delete, yes)?;
            Ok(0)
        }
        Command::Doctor => doctor(&cfg).map(exit_code),
        Command::Mcp => {
            mcp::serve(&cfg)?;
            Ok(0)
        }
        Command::Completions { shell } => {
            clap_complete::generate(shell, &mut Cli::command(), "rux", &mut std::io::stdout());
            Ok(0)
        }
    }
}

/// Write or update `rust-toolchain.toml`, preserving other keys when it already parses.
fn write_toolchain_file(dir: &Path, spec: &str) -> Result<()> {
    let path = dir.join("rust-toolchain.toml");
    let mut doc: toml::Table = std::fs::read_to_string(&path)
        .ok()
        .and_then(|s| toml::from_str(&s).ok())
        .unwrap_or_default();
    let tc = doc
        .entry("toolchain")
        .or_insert_with(|| toml::Value::Table(Default::default()));
    if let Some(t) = tc.as_table_mut() {
        t.insert("channel".into(), toml::Value::String(spec.to_string()));
        t.entry("components").or_insert_with(|| {
            toml::Value::Array(
                ["clippy", "rustfmt", "rust-analyzer"]
                    .iter()
                    .map(|c| toml::Value::String(c.to_string()))
                    .collect(),
            )
        });
    }
    std::fs::write(&path, toml::to_string_pretty(&doc)?)?;
    Ok(())
}

fn doctor(cfg: &Config) -> Result<bool> {
    let mut healthy = true;
    let mut line = |ok: bool, warn_only: bool, msg: String| {
        let mark = if ok {
            "✓"
        } else if warn_only {
            "!"
        } else {
            "✗"
        };
        if !ok && !warn_only {
            healthy = false;
        }
        println!("{mark} {msg}");
    };
    line(
        true,
        false,
        format!(
            "rux {} on {}",
            env!("CARGO_PKG_VERSION"),
            toolchain::host_triple()
        ),
    );
    line(true, false, format!("home: {}", cfg.home.display()));
    line(
        true,
        false,
        format!(
            "target mode: {:?}, budget {}",
            cfg.target_mode,
            human(cfg.max_cache)
        ),
    );

    let cwd = cwd()?;
    let chosen = toolchain::choose(cfg, &cwd)?;
    let installed = toolchain::is_installed(cfg, &chosen.spec);
    line(
        installed,
        true,
        format!(
            "toolchain: {} (from {}){}",
            chosen.spec,
            chosen.source,
            if installed {
                ""
            } else {
                " — not installed yet, will install on first use"
            }
        ),
    );
    if installed {
        let dir = toolchain::dir_for(cfg, &chosen.spec);
        for tool in ["rustc", "cargo", "cargo-clippy", "rustfmt", "rust-analyzer"] {
            let p = dir.join("bin").join(tool);
            line(p.is_file(), tool == "rust-analyzer", tool.to_string());
        }
    }
    match project::workspace_root(&cwd) {
        Some(root) => {
            line(true, false, format!("project: {}", root.display()));
            match project::target_dir(cfg, &root) {
                Some(t) => line(true, false, format!("build output: {}", t.display())),
                None => line(true, false, "build output: ./target (local mode)".into()),
            }
        }
        None => line(
            true,
            true,
            "no Cargo.toml here (project commands will fail)".into(),
        ),
    }
    line(
        runner::which("git").is_some(),
        true,
        "git (needed to share build output across worktrees)".into(),
    );
    line(
        runner::which("sccache").is_some(),
        true,
        "sccache (optional: caches dependency compilation)".into(),
    );
    line(
        runner::which("cargo-nextest").is_some(),
        true,
        "cargo-nextest (optional: faster test runner)".into(),
    );
    if runner::which("rustup").is_some() {
        line(
            true,
            true,
            "rustup also installed: rux runs its own toolchains and does not touch rustup's".into(),
        );
    }
    Ok(healthy)
}
