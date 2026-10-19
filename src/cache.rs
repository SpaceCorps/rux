use anyhow::{bail, Result};
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::time::SystemTime;
use walkdir::WalkDir;

pub fn home() -> PathBuf {
    if let Some(h) = std::env::var_os("RUX_HOME") {
        return h.into();
    }
    PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".rux")
}

fn dir_size(p: &Path) -> u64 {
    WalkDir::new(p)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter_map(|e| e.metadata().ok())
        .filter(|m| m.is_file())
        .map(|m| m.len())
        .sum()
}

fn parse_size(s: &str) -> Result<u64> {
    let s = s.trim().to_uppercase();
    let (num, mult) = [("TB", 1u64 << 40), ("GB", 1 << 30), ("MB", 1 << 20), ("KB", 1 << 10), ("B", 1)]
        .into_iter()
        .find_map(|(suf, m)| s.strip_suffix(suf).map(|n| (n.trim().to_string(), m)))
        .unwrap_or((s.clone(), 1));
    match num.parse::<f64>() {
        Ok(n) => Ok((n * mult as f64) as u64),
        Err(_) => bail!("invalid size: {s}"),
    }
}

fn human(b: u64) -> String {
    let g = b as f64 / (1u64 << 30) as f64;
    if g >= 1.0 { format!("{g:.1} GB") } else { format!("{:.1} MB", b as f64 / (1u64 << 20) as f64) }
}

#[derive(Serialize)]
struct Status {
    home: String,
    cache_bytes: u64,
    entries: usize,
}

pub fn status(json: bool) -> Result<()> {
    let cache = home().join("cache");
    let entries = std::fs::read_dir(&cache).map(|d| d.count()).unwrap_or(0);
    let s = Status { home: home().display().to_string(), cache_bytes: dir_size(&cache), entries };
    if json {
        println!("{}", serde_json::to_string_pretty(&s)?);
    } else {
        println!("home:    {}\ncache:   {} ({} entries)", s.home, human(s.cache_bytes), s.entries);
    }
    Ok(())
}

/// Last-use time of an entry: newest file atime/mtime inside it. The directory's
/// own atime is ignored because merely listing it (as rux does) updates it.
fn last_used(p: &Path) -> SystemTime {
    WalkDir::new(p)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter_map(|e| e.metadata().ok())
        .filter(|m| m.is_file())
        .flat_map(|m| [m.accessed().ok(), m.modified().ok()])
        .flatten()
        .max()
        .unwrap_or(SystemTime::UNIX_EPOCH)
}

/// Evict whole cache entries (top-level dirs/files under cache/), oldest first.
pub fn gc(max: &str, dry_run: bool) -> Result<()> {
    let budget = parse_size(max)?;
    let cache = home().join("cache");
    let mut entries: Vec<(PathBuf, u64, SystemTime)> = std::fs::read_dir(&cache)
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok())
        .map(|e| {
            let p = e.path();
            let size = if p.is_dir() { dir_size(&p) } else { e.metadata().map(|m| m.len()).unwrap_or(0) };
            let t = last_used(&p);
            (p, size, t)
        })
        .collect();
    let mut total: u64 = entries.iter().map(|e| e.1).sum();
    entries.sort_by_key(|e| e.2);
    let mut freed = 0;
    for (p, size, _) in entries {
        if total <= budget {
            break;
        }
        println!("{} {} ({})", if dry_run { "would remove" } else { "removing" }, p.display(), human(size));
        if !dry_run {
            if p.is_dir() { std::fs::remove_dir_all(&p)?; } else { std::fs::remove_file(&p)?; }
        }
        total -= size;
        freed += size;
    }
    println!("freed {}; cache now {}", human(freed), human(total));
    Ok(())
}

#[derive(Serialize)]
struct TargetDir {
    path: String,
    bytes: u64,
}

/// Read-only: lists cargo `target/` dirs (identified by CACHEDIR.TAG) under `path`.
pub fn scan(path: &Path, json: bool) -> Result<()> {
    let mut found = vec![];
    let mut it = WalkDir::new(path).into_iter();
    while let Some(Ok(e)) = it.next() {
        if e.file_type().is_dir() {
            if e.path().join("CACHEDIR.TAG").exists() && e.file_name() == "target" {
                found.push(TargetDir { path: e.path().display().to_string(), bytes: dir_size(e.path()) });
                it.skip_current_dir();
            } else if e.file_name() == "node_modules" || e.file_name() == ".git" {
                it.skip_current_dir();
            }
        }
    }
    found.sort_by(|a, b| b.bytes.cmp(&a.bytes));
    if json {
        println!("{}", serde_json::to_string_pretty(&found)?);
    } else {
        for t in &found {
            println!("{:>10}  {}", human(t.bytes), t.path);
        }
        println!("total {}", human(found.iter().map(|t| t.bytes).sum()));
    }
    Ok(())
}
