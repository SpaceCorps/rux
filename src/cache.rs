//! Management of the rux store: build output (`targets/`), cache (`cache/`) and toolchains.

use crate::config::{dir_size, human, parse_size, Config};
use crate::project::{self, TargetMeta, MARKER, META};
use crate::toolchain;
use anyhow::{bail, Result};
use serde::Serialize;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use walkdir::WalkDir;

/// Entries used within this window are never evicted (a build may be running).
const IN_USE_WINDOW: Duration = Duration::from_secs(30 * 60);
const AUTO_GC_INTERVAL: Duration = Duration::from_secs(10 * 60);
const TOOLCHAIN_IDLE: Duration = Duration::from_secs(60 * 24 * 3600);

#[derive(Serialize, Clone)]
pub struct Entry {
    pub name: String,
    pub kind: &'static str,
    pub path: String,
    pub bytes: u64,
    pub idle_secs: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub root: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

fn idle_secs(t: SystemTime) -> u64 {
    SystemTime::now()
        .duration_since(t)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn last_used(dir: &Path) -> SystemTime {
    fs::metadata(dir.join(MARKER))
        .or_else(|_| fs::metadata(dir))
        .and_then(|m| m.modified())
        .unwrap_or(SystemTime::UNIX_EPOCH)
}

fn entries_in(dir: PathBuf, kind: &'static str) -> Vec<Entry> {
    let mut v: Vec<Entry> = fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok())
        .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
        .map(|e| {
            let p = e.path();
            let root = fs::read_to_string(p.join(META))
                .ok()
                .and_then(|s| serde_json::from_str::<TargetMeta>(&s).ok())
                .map(|m| m.root);
            let version = toolchain::read_installed(&p).map(|i| i.version);
            Entry {
                name: e.file_name().to_string_lossy().into_owned(),
                kind,
                bytes: if p.is_dir() {
                    dir_size(&p)
                } else {
                    e.metadata().map(|m| m.len()).unwrap_or(0)
                },
                idle_secs: idle_secs(last_used(&p)),
                path: p.display().to_string(),
                root,
                version,
            }
        })
        .collect();
    v.sort_by_key(|e| e.idle_secs);
    v
}

fn ago(secs: u64) -> String {
    match secs {
        0..=89 => "just now".into(),
        90..=5399 => format!("{}m ago", secs / 60),
        5400..=172_799 => format!("{}h ago", secs / 3600),
        _ => format!("{}d ago", secs / 86400),
    }
}

#[derive(Serialize)]
struct Status {
    home: String,
    budget_bytes: u64,
    used_bytes: u64,
    default_toolchain: Option<String>,
    target_mode: String,
    toolchains: Vec<Entry>,
    targets: Vec<Entry>,
    cache: Vec<Entry>,
}

pub fn status_value(cfg: &Config) -> serde_json::Value {
    let targets = entries_in(cfg.targets(), "target");
    let cache = entries_in(cfg.cache(), "cache");
    let toolchains = entries_in(cfg.toolchains(), "toolchain");
    let used: u64 = targets.iter().chain(cache.iter()).map(|e| e.bytes).sum();
    let st = Status {
        home: cfg.home.display().to_string(),
        budget_bytes: cfg.max_cache,
        used_bytes: used,
        default_toolchain: toolchain::global_default(cfg),
        target_mode: format!("{:?}", cfg.target_mode).to_lowercase(),
        toolchains,
        targets,
        cache,
    };
    serde_json::to_value(st).unwrap_or_default()
}

pub fn status(cfg: &Config, json: bool) -> Result<()> {
    let v = status_value(cfg);
    if json {
        println!("{}", serde_json::to_string_pretty(&v)?);
        return Ok(());
    }
    let st: serde_json::Value = v;
    let list =
        |key: &str| -> Vec<Entry> { serde_json::from_value(st[key].clone()).unwrap_or_default() };
    println!("rux home   {}", st["home"].as_str().unwrap_or(""));
    println!(
        "target     {} mode",
        st["target_mode"].as_str().unwrap_or("")
    );
    println!(
        "build data {} of {} budget",
        human(st["used_bytes"].as_u64().unwrap_or(0)),
        human(st["budget_bytes"].as_u64().unwrap_or(0))
    );
    println!();
    println!("Toolchains");
    for e in list("toolchains") {
        println!(
            "  {:<22} {:>9}  {}  (used {})",
            e.name,
            human(e.bytes),
            e.version.unwrap_or_default(),
            ago(e.idle_secs)
        );
    }
    println!("\nBuild output");
    let targets = list("targets");
    if targets.is_empty() {
        println!("  (none yet)");
    }
    for e in targets {
        println!(
            "  {:<30} {:>9}  used {}  {}",
            e.name,
            human(e.bytes),
            ago(e.idle_secs),
            e.root.unwrap_or_default()
        );
    }
    Ok(())
}

impl<'de> serde::Deserialize<'de> for Entry {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        let v = serde_json::Value::deserialize(d)?;
        Ok(Entry {
            name: v["name"].as_str().unwrap_or("").to_string(),
            kind: "",
            path: v["path"].as_str().unwrap_or("").to_string(),
            bytes: v["bytes"].as_u64().unwrap_or(0),
            idle_secs: v["idle_secs"].as_u64().unwrap_or(0),
            root: v["root"].as_str().map(str::to_string),
            version: v["version"].as_str().map(str::to_string),
        })
    }
}

#[derive(Serialize, Default)]
pub struct GcResult {
    pub removed: Vec<String>,
    pub freed_bytes: u64,
    pub remaining_bytes: u64,
    pub budget_bytes: u64,
    pub dry_run: bool,
}

pub struct GcOptions {
    pub max: Option<String>,
    pub dry_run: bool,
    pub toolchains: bool,
    pub auto: bool,
    pub quiet: bool,
}

pub fn gc(cfg: &Config, opts: &GcOptions) -> Result<GcResult> {
    fs::create_dir_all(&cfg.home)?;
    let stamp = cfg.home.join(".last-gc");
    let lock = cfg.home.join(".gc.lock");
    if opts.auto {
        let recent = fs::metadata(&stamp)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| SystemTime::now().duration_since(t).ok())
            .map(|d| d < AUTO_GC_INTERVAL)
            .unwrap_or(false);
        if recent {
            return Ok(GcResult::default());
        }
    }
    // One GC at a time; a stale lock (>1h) is ignored.
    if let Ok(m) = fs::metadata(&lock) {
        let fresh = m
            .modified()
            .ok()
            .and_then(|t| SystemTime::now().duration_since(t).ok())
            .map(|d| d < Duration::from_secs(3600))
            .unwrap_or(false);
        if fresh {
            if opts.auto {
                return Ok(GcResult::default());
            }
            bail!(
                "another rux gc is running (remove {} if that is wrong)",
                lock.display()
            );
        }
        fs::remove_file(&lock).ok();
    }
    fs::write(&lock, b"")?;
    let result = gc_inner(cfg, opts);
    fs::remove_file(&lock).ok();
    if !opts.dry_run {
        fs::write(&stamp, b"").ok();
    }
    result
}

fn gc_inner(cfg: &Config, opts: &GcOptions) -> Result<GcResult> {
    let budget = match &opts.max {
        Some(m) => parse_size(m)?,
        None => cfg.max_cache,
    };
    let say = |s: String| {
        if !opts.quiet {
            println!("{s}");
        }
    };
    let mut res = GcResult {
        budget_bytes: budget,
        dry_run: opts.dry_run,
        ..Default::default()
    };

    let mut entries: Vec<Entry> = entries_in(cfg.targets(), "target");
    entries.extend(entries_in(cfg.cache(), "cache"));
    let mut total: u64 = entries.iter().map(|e| e.bytes).sum();
    // Oldest first.
    entries.sort_by_key(|e| std::cmp::Reverse(e.idle_secs));
    for e in &entries {
        if total <= budget {
            break;
        }
        if Duration::from_secs(e.idle_secs) < IN_USE_WINDOW {
            say(format!("keeping {} (used recently)", e.name));
            continue;
        }
        say(format!(
            "{} {} ({}, idle {})",
            if opts.dry_run {
                "would remove"
            } else {
                "removing"
            },
            e.name,
            human(e.bytes),
            ago(e.idle_secs)
        ));
        if !opts.dry_run {
            let p = Path::new(&e.path);
            if p.is_dir() {
                fs::remove_dir_all(p)?;
            } else {
                fs::remove_file(p)?;
            }
        }
        total -= e.bytes;
        res.freed_bytes += e.bytes;
        res.removed.push(e.name.clone());
    }

    if opts.toolchains {
        let default = toolchain::global_default(cfg);
        for e in entries_in(cfg.toolchains(), "toolchain") {
            if Duration::from_secs(e.idle_secs) < TOOLCHAIN_IDLE
                || Some(&e.name) == default.as_ref()
            {
                continue;
            }
            say(format!(
                "{} toolchain {} ({}, idle {})",
                if opts.dry_run {
                    "would remove"
                } else {
                    "removing"
                },
                e.name,
                human(e.bytes),
                ago(e.idle_secs)
            ));
            if !opts.dry_run {
                fs::remove_dir_all(&e.path)?;
            }
            res.freed_bytes += e.bytes;
            res.removed.push(format!("toolchain:{}", e.name));
        }
    }
    // Leftover downloads are only useful for resuming an install.
    if !opts.dry_run {
        let _ = fs::remove_dir_all(cfg.downloads());
    }
    res.remaining_bytes = total;
    say(format!(
        "freed {}; build data now {} (budget {})",
        human(res.freed_bytes),
        human(total),
        human(budget)
    ));
    Ok(res)
}

/// Remove the managed build dir of the project at `cwd`.
pub fn clean(cfg: &Config, cwd: &Path) -> Result<()> {
    let Some(root) = project::workspace_root(cwd) else {
        bail!("no Cargo.toml found")
    };
    match project::target_dir(cfg, &root) {
        Some(t) if t.is_dir() => {
            let size = dir_size(&t);
            fs::remove_dir_all(&t)?;
            println!("removed {} ({})", t.display(), human(size));
        }
        Some(_) => println!("nothing to clean"),
        None => bail!("target_mode is 'local'; run `cargo clean`"),
    }
    Ok(())
}

#[derive(Serialize)]
pub struct Found {
    pub path: String,
    pub bytes: u64,
}

/// Find cargo `target/` directories (parent has Cargo.toml, dir has CACHEDIR.TAG).
pub fn scan(path: &Path, json: bool, delete: bool, yes: bool) -> Result<()> {
    let mut found = vec![];
    let mut it = WalkDir::new(path).into_iter();
    while let Some(Ok(e)) = it.next() {
        if !e.file_type().is_dir() {
            continue;
        }
        let name = e.file_name().to_string_lossy();
        if name == "target"
            && e.path().join("CACHEDIR.TAG").exists()
            && e.path()
                .parent()
                .map(|p| p.join("Cargo.toml").is_file())
                .unwrap_or(false)
        {
            found.push(Found {
                path: e.path().display().to_string(),
                bytes: dir_size(e.path()),
            });
            it.skip_current_dir();
        } else if name == "node_modules" || name == ".git" {
            it.skip_current_dir();
        }
    }
    found.sort_by_key(|f| std::cmp::Reverse(f.bytes));
    let total: u64 = found.iter().map(|f| f.bytes).sum();
    if json {
        println!(
            "{}",
            serde_json::json!({ "targets": found, "total_bytes": total })
        );
    } else {
        for f in &found {
            println!("{:>10}  {}", human(f.bytes), f.path);
        }
        println!("{:>10}  total in {} directories", human(total), found.len());
    }
    if delete {
        if !yes {
            bail!("--delete removes the directories listed above; re-run with --yes to confirm");
        }
        for f in &found {
            fs::remove_dir_all(&f.path)?;
            eprintln!("deleted {}", f.path);
        }
        eprintln!("freed {}", human(total));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::TargetMode;

    fn cfg_in(dir: &Path) -> Config {
        Config {
            home: dir.to_path_buf(),
            max_cache: 4 << 20,
            target_mode: TargetMode::Shared,
            sccache: Some(false),
        }
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rux-{name}-{}", std::process::id()));
        fs::remove_dir_all(&d).ok();
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn make_target(cfg: &Config, name: &str, bytes: usize, idle: Duration) {
        let d = cfg.targets().join(name);
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("blob"), vec![0u8; bytes]).unwrap();
        let marker = d.join(MARKER);
        fs::write(&marker, b"").unwrap();
        let f = fs::File::options().write(true).open(&marker).unwrap();
        f.set_modified(SystemTime::now() - idle).unwrap();
    }

    #[test]
    fn evicts_oldest_first_and_keeps_in_use() {
        let home = tmp("gc");
        let cfg = cfg_in(&home);
        make_target(&cfg, "old", 3 << 20, Duration::from_secs(10 * 3600));
        make_target(&cfg, "mid", 3 << 20, Duration::from_secs(5 * 3600));
        make_target(&cfg, "busy", 3 << 20, Duration::from_secs(5));
        let opts = GcOptions {
            max: Some("4MB".into()),
            dry_run: false,
            toolchains: false,
            auto: false,
            quiet: true,
        };
        let r = gc(&cfg, &opts).unwrap();
        assert_eq!(r.removed, vec!["old", "mid"]);
        assert!(cfg.targets().join("busy").exists());
        assert!(!cfg.targets().join("old").exists());
        fs::remove_dir_all(&home).ok();
    }

    #[test]
    fn dry_run_removes_nothing() {
        let home = tmp("dry");
        let cfg = cfg_in(&home);
        make_target(&cfg, "old", 3 << 20, Duration::from_secs(10 * 3600));
        let opts = GcOptions {
            max: Some("1MB".into()),
            dry_run: true,
            toolchains: false,
            auto: false,
            quiet: true,
        };
        let r = gc(&cfg, &opts).unwrap();
        assert_eq!(r.removed, vec!["old"]);
        assert!(cfg.targets().join("old").exists());
        fs::remove_dir_all(&home).ok();
    }

    #[test]
    fn scan_finds_cargo_targets_only() {
        let root = tmp("scan");
        let proj = root.join("p");
        fs::create_dir_all(proj.join("target")).unwrap();
        fs::write(proj.join("Cargo.toml"), "").unwrap();
        fs::write(proj.join("target/CACHEDIR.TAG"), "").unwrap();
        fs::write(proj.join("target/x"), vec![0u8; 100]).unwrap();
        let other = root.join("q/target");
        fs::create_dir_all(&other).unwrap();
        fs::write(other.join("CACHEDIR.TAG"), "").unwrap();
        // q has no Cargo.toml -> not a cargo target
        scan(&root, true, true, false).unwrap_err(); // --delete without --yes refuses
        assert!(proj.join("target").exists());
        scan(&root, true, true, true).unwrap();
        assert!(!proj.join("target").exists());
        assert!(other.exists());
        fs::remove_dir_all(&root).ok();
    }
}
