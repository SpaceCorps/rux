//! Runs cargo and friends inside the resolved toolchain and managed target dir,
//! and turns the results into a structured `Report`.

use crate::config::Config;
use crate::project;
use crate::toolchain::{self, Resolved};
use anyhow::{Context, Result};
use serde::Serialize;
use serde_json::Value;
use std::io::{BufRead, BufReader, IsTerminal};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

const MAX_DIAGS: usize = 50;
const TAIL_BYTES: usize = 6000;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Stream cargo's normal output to the terminal.
    Human,
    /// Capture everything; the caller prints/returns the `Report`.
    Quiet,
}

pub struct Ctx {
    pub cfg: Config,
    pub tc: Resolved,
    pub cwd: PathBuf,
    pub root: Option<PathBuf>,
    pub target: Option<PathBuf>,
}

impl Ctx {
    pub fn new(cfg: &Config, cwd: &Path) -> Result<Self> {
        let cwd = cwd
            .canonicalize()
            .with_context(|| format!("no such directory: {}", cwd.display()))?;
        let tc = toolchain::resolve(cfg, &cwd)?;
        let root = project::workspace_root(&cwd);
        let target = match &root {
            Some(r) => project::target_dir(cfg, r),
            None => None,
        };
        if let (Some(t), Some(r)) = (&target, &root) {
            project::touch_target(t, r)?;
        }
        Ok(Self {
            cfg: cfg.clone(),
            tc,
            cwd,
            root,
            target,
        })
    }

    pub fn need_project(&self) -> Result<&Path> {
        self.root.as_deref().ok_or_else(|| {
            anyhow::anyhow!(
                "no Cargo.toml found in {} or any parent",
                self.cwd.display()
            )
        })
    }

    /// A command running `program` from the toolchain (or PATH for non-Rust tools) with rux's environment.
    pub fn command(&self, program: &str) -> Command {
        let tool = self.tc.tool(program);
        let mut cmd = if tool.is_file() {
            Command::new(tool)
        } else {
            Command::new(program)
        };
        cmd.current_dir(&self.cwd);

        let mut paths = vec![self.tc.bin()];
        if let Some(p) = std::env::var_os("PATH") {
            paths.extend(std::env::split_paths(&p));
        }
        if let Ok(joined) = std::env::join_paths(paths) {
            cmd.env("PATH", joined);
        }
        cmd.env_remove("RUSTUP_TOOLCHAIN");
        cmd.env("RUX_TOOLCHAIN_RESOLVED", &self.tc.spec);
        if std::env::var_os("CARGO_TARGET_DIR").is_none() {
            if let Some(t) = &self.target {
                cmd.env("CARGO_TARGET_DIR", t);
            }
        }
        if std::env::var_os("RUSTC_WRAPPER").is_none() && self.use_sccache() {
            cmd.env("RUSTC_WRAPPER", "sccache");
        }
        cmd
    }

    fn use_sccache(&self) -> bool {
        match self.cfg.sccache {
            Some(b) => b,
            None => which("sccache").is_some(),
        }
    }

    pub fn has_cargo_subcommand(&self, sub: &str) -> bool {
        self.tc.tool(&format!("cargo-{sub}")).is_file() || which(&format!("cargo-{sub}")).is_some()
    }
}

pub fn which(name: &str) -> Option<PathBuf> {
    let paths = std::env::var_os("PATH")?;
    std::env::split_paths(&paths)
        .map(|d| {
            d.join(if cfg!(windows) {
                format!("{name}.exe")
            } else {
                name.to_string()
            })
        })
        .find(|p| p.is_file())
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Diag {
    pub level: String,
    pub code: Option<String>,
    pub message: String,
    pub file: Option<String>,
    pub line: Option<u64>,
    pub col: Option<u64>,
}

#[derive(Serialize, Clone, Debug)]
pub struct Step {
    pub name: String,
    pub ok: bool,
    pub errors: usize,
    pub warnings: usize,
    pub duration_ms: u128,
    pub diagnostics: Vec<Diag>,
    pub diagnostics_truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_tail: Option<String>,
}

#[derive(Serialize, Clone, Debug)]
pub struct Report {
    pub ok: bool,
    pub toolchain: String,
    pub steps: Vec<Step>,
    pub duration_ms: u128,
}

impl Report {
    pub fn new(ctx: &Ctx, steps: Vec<Step>, started: Instant) -> Self {
        Self {
            ok: steps.iter().all(|s| s.ok),
            toolchain: ctx.tc.spec.clone(),
            steps,
            duration_ms: started.elapsed().as_millis(),
        }
    }

    pub fn print_summary(&self) {
        for s in &self.steps {
            let mark = if s.ok { "✓" } else { "✗" };
            let mut line = format!("{mark} {:<8}", s.name);
            if s.errors > 0 || s.warnings > 0 {
                line += &format!(
                    " {} error{}, {} warning{}",
                    s.errors,
                    plural(s.errors),
                    s.warnings,
                    plural(s.warnings)
                );
            }
            line += &format!("  ({:.1}s)", s.duration_ms as f64 / 1000.0);
            eprintln!("{line}");
        }
    }
}

fn plural(n: usize) -> &'static str {
    if n == 1 {
        ""
    } else {
        "s"
    }
}

pub fn tail(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut start = s.len() - max;
    while !s.is_char_boundary(start) {
        start += 1;
    }
    format!("…{}", &s[start..])
}

/// Parse one line of `--message-format=json` output.
pub fn parse_message(line: &str) -> Option<(Diag, Option<String>)> {
    let v: Value = serde_json::from_str(line).ok()?;
    if v.get("reason")?.as_str()? != "compiler-message" {
        return None;
    }
    let m = v.get("message")?;
    let level = m.get("level")?.as_str()?;
    if level != "error" && level != "warning" {
        return None;
    }
    let message = m.get("message")?.as_str()?.to_string();
    let is_summary = message.starts_with("aborting due to")
        || (message
            .split_whitespace()
            .nth(1)
            .map(|w| w.starts_with("warning"))
            .unwrap_or(false)
            && message.ends_with("emitted"));
    if is_summary {
        return None;
    }
    let primary = m.get("spans").and_then(|s| s.as_array()).and_then(|spans| {
        spans.iter().find(|s| {
            s.get("is_primary")
                .and_then(|p| p.as_bool())
                .unwrap_or(false)
        })
    });
    let diag = Diag {
        level: level.to_string(),
        code: m
            .get("code")
            .and_then(|c| c.get("code"))
            .and_then(|c| c.as_str())
            .map(str::to_string),
        message,
        file: primary
            .and_then(|s| s.get("file_name"))
            .and_then(|f| f.as_str())
            .map(str::to_string),
        line: primary
            .and_then(|s| s.get("line_start"))
            .and_then(|f| f.as_u64()),
        col: primary
            .and_then(|s| s.get("column_start"))
            .and_then(|f| f.as_u64()),
    };
    let rendered = m
        .get("rendered")
        .and_then(|r| r.as_str())
        .map(str::to_string);
    Some((diag, rendered))
}

/// Run `cargo <args> --message-format=json` and collect diagnostics.
pub fn cargo_json(ctx: &Ctx, name: &str, args: &[String], mode: Mode) -> Result<Step> {
    let started = Instant::now();
    let color = mode == Mode::Human && std::io::stderr().is_terminal();
    let format = if color {
        "json-diagnostic-rendered-ansi"
    } else {
        "json"
    };
    let mut cmd = ctx.command("cargo");
    cmd.args(args).arg(format!("--message-format={format}"));
    cmd.stdout(Stdio::piped());
    cmd.stderr(if mode == Mode::Human {
        Stdio::inherit()
    } else {
        Stdio::piped()
    });
    let mut child = cmd.spawn().context("failed to start cargo")?;

    let stderr_handle = child.stderr.take().map(|mut e| {
        std::thread::spawn(move || {
            let mut s = String::new();
            let _ = std::io::Read::read_to_string(&mut e, &mut s);
            s
        })
    });

    let (mut errors, mut warnings) = (0usize, 0usize);
    let mut diagnostics = vec![];
    let mut truncated = false;
    let mut build_ok = None;
    let mut seen = std::collections::HashSet::new();
    for line in BufReader::new(child.stdout.take().unwrap())
        .lines()
        .map_while(|l| l.ok())
    {
        if let Some((d, rendered)) = parse_message(&line) {
            // `--all-targets` compiles shared code more than once; report each diagnostic once.
            let key = (
                d.level.clone(),
                d.code.clone(),
                d.message.clone(),
                d.file.clone(),
                d.line,
                d.col,
            );
            if !seen.insert(key) {
                continue;
            }
            if d.level == "error" {
                errors += 1;
            } else {
                warnings += 1;
            }
            if mode == Mode::Human {
                if let Some(r) = rendered {
                    eprint!("{r}");
                }
            }
            if diagnostics.len() < MAX_DIAGS {
                diagnostics.push(d);
            } else {
                truncated = true;
            }
        } else if let Ok(v) = serde_json::from_str::<Value>(&line) {
            if v.get("reason").and_then(|r| r.as_str()) == Some("build-finished") {
                build_ok = v.get("success").and_then(|s| s.as_bool());
            }
        }
    }
    let status = child.wait()?;
    let stderr_text = stderr_handle
        .map(|h| h.join().unwrap_or_default())
        .unwrap_or_default();
    let ok = status.success() && build_ok.unwrap_or(true) && errors == 0;
    // When cargo fails without a compiler error (bad flag, missing dep, offline...), keep its stderr.
    let output_tail = (!ok && errors == 0 && !stderr_text.trim().is_empty())
        .then(|| tail(&stderr_text, TAIL_BYTES));
    Ok(Step {
        name: name.to_string(),
        ok,
        errors,
        warnings,
        duration_ms: started.elapsed().as_millis(),
        diagnostics,
        diagnostics_truncated: truncated,
        output_tail,
    })
}

/// Run a command to completion. Human mode streams it; Quiet captures a tail of the output.
pub fn passthrough(
    ctx: &Ctx,
    name: &str,
    program: &str,
    args: &[String],
    mode: Mode,
) -> Result<Step> {
    let started = Instant::now();
    let mut cmd = ctx.command(program);
    cmd.args(args);
    if mode == Mode::Human {
        let status = cmd
            .status()
            .with_context(|| format!("failed to start {program}"))?;
        return Ok(Step {
            name: name.to_string(),
            ok: status.success(),
            errors: 0,
            warnings: 0,
            duration_ms: started.elapsed().as_millis(),
            diagnostics: vec![],
            diagnostics_truncated: false,
            output_tail: None,
        });
    }
    let out = cmd
        .output()
        .with_context(|| format!("failed to start {program}"))?;
    let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&out.stderr));
    Ok(Step {
        name: name.to_string(),
        ok: out.status.success(),
        errors: 0,
        warnings: 0,
        duration_ms: started.elapsed().as_millis(),
        diagnostics: vec![],
        diagnostics_truncated: false,
        output_tail: Some(tail(&text, TAIL_BYTES)),
    })
}

fn s(v: &[&str]) -> Vec<String> {
    v.iter().map(|x| x.to_string()).collect()
}

fn with(base: &[&str], extra: &[String]) -> Vec<String> {
    let mut v = s(base);
    v.extend(extra.iter().cloned());
    v
}

pub fn check(ctx: &Ctx, fix: bool, extra: &[String], mode: Mode) -> Result<Report> {
    let started = Instant::now();
    ctx.need_project()?;
    let mut steps = vec![];
    steps.push(if fix {
        passthrough(ctx, "fmt", "cargo", &s(&["fmt"]), mode)?
    } else {
        passthrough(ctx, "fmt", "cargo", &s(&["fmt", "--check"]), mode)?
    });
    let lint = if fix {
        // Fixing needs the human-facing clippy output; rustfix edits the files itself.
        passthrough(
            ctx,
            "clippy",
            "cargo",
            &with(
                &[
                    "clippy",
                    "--fix",
                    "--allow-dirty",
                    "--allow-staged",
                    "--all-targets",
                ],
                extra,
            ),
            mode,
        )?
    } else {
        cargo_json(
            ctx,
            "clippy",
            &with(&["clippy", "--all-targets"], extra),
            mode,
        )?
    };
    steps.push(lint);
    Ok(Report::new(ctx, steps, started))
}

pub fn build(ctx: &Ctx, extra: &[String], mode: Mode) -> Result<Report> {
    let started = Instant::now();
    ctx.need_project()?;
    let step = cargo_json(ctx, "build", &with(&["build"], extra), mode)?;
    Ok(Report::new(ctx, vec![step], started))
}

pub fn quick_check(ctx: &Ctx, extra: &[String], mode: Mode) -> Result<Report> {
    let started = Instant::now();
    ctx.need_project()?;
    let step = cargo_json(
        ctx,
        "check",
        &with(&["check", "--all-targets"], extra),
        mode,
    )?;
    Ok(Report::new(ctx, vec![step], started))
}

pub fn lint(ctx: &Ctx, extra: &[String], mode: Mode) -> Result<Report> {
    let started = Instant::now();
    ctx.need_project()?;
    let step = cargo_json(
        ctx,
        "clippy",
        &with(&["clippy", "--all-targets"], extra),
        mode,
    )?;
    Ok(Report::new(ctx, vec![step], started))
}

pub fn fmt(ctx: &Ctx, check_only: bool, extra: &[String], mode: Mode) -> Result<Report> {
    let started = Instant::now();
    ctx.need_project()?;
    let mut args = s(&["fmt"]);
    if check_only {
        args.push("--check".into());
    }
    args.extend(extra.iter().cloned());
    let step = passthrough(ctx, "fmt", "cargo", &args, mode)?;
    Ok(Report::new(ctx, vec![step], started))
}

pub fn test(ctx: &Ctx, extra: &[String], mode: Mode) -> Result<Report> {
    let started = Instant::now();
    ctx.need_project()?;
    let args = if ctx.has_cargo_subcommand("nextest") {
        with(&["nextest", "run"], extra)
    } else {
        with(&["test"], extra)
    };
    let step = passthrough(ctx, "test", "cargo", &args, mode)?;
    Ok(Report::new(ctx, vec![step], started))
}

/// After a build-ish command, evict old build output in the background if over budget.
pub fn spawn_background_gc() {
    if std::env::var_os("RUX_NO_AUTO_GC").is_some() {
        return;
    }
    if let Ok(exe) = std::env::current_exe() {
        let _ = Command::new(exe)
            .args(["gc", "--auto"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_error_message() {
        let line = r#"{"reason":"compiler-message","message":{"level":"error","message":"mismatched types","code":{"code":"E0308"},"spans":[{"file_name":"src/main.rs","line_start":3,"column_start":9,"is_primary":true}],"rendered":"error[E0308]\n"}}"#;
        let (d, r) = parse_message(line).unwrap();
        assert_eq!(d.code.as_deref(), Some("E0308"));
        assert_eq!(d.file.as_deref(), Some("src/main.rs"));
        assert_eq!((d.line, d.col), (Some(3), Some(9)));
        assert!(r.unwrap().starts_with("error"));
    }

    #[test]
    fn skips_summaries_and_notes() {
        let sum = r#"{"reason":"compiler-message","message":{"level":"warning","message":"2 warnings emitted","code":null,"spans":[],"rendered":""}}"#;
        let abort = r#"{"reason":"compiler-message","message":{"level":"error","message":"aborting due to 1 previous error","code":null,"spans":[],"rendered":""}}"#;
        let note = r#"{"reason":"compiler-message","message":{"level":"note","message":"x","code":null,"spans":[],"rendered":""}}"#;
        assert!(parse_message(sum).is_none());
        assert!(parse_message(abort).is_none());
        assert!(parse_message(note).is_none());
        assert!(parse_message("not json").is_none());
        assert!(parse_message(r#"{"reason":"compiler-artifact"}"#).is_none());
    }

    #[test]
    fn tail_is_char_safe() {
        let t = tail("ééééé", 5);
        assert!(t.starts_with('…'));
    }
}
