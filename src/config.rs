use anyhow::{bail, Context, Result};
use serde::Deserialize;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetMode {
    /// One build dir per git repository (shared by all of its worktrees).
    Shared,
    /// One build dir per workspace path.
    Project,
    /// Cargo's normal `./target`.
    Local,
}

impl TargetMode {
    pub fn parse(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "shared" => Ok(Self::Shared),
            "project" => Ok(Self::Project),
            "local" => Ok(Self::Local),
            other => bail!("invalid target_mode '{other}' (expected shared, project or local)"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Config {
    pub home: PathBuf,
    pub max_cache: u64,
    pub target_mode: TargetMode,
    /// `None` = auto-detect sccache on PATH.
    pub sccache: Option<bool>,
}

#[derive(Deserialize, Default)]
struct RawConfig {
    max_cache: Option<String>,
    target_mode: Option<String>,
    sccache: Option<bool>,
}

pub const DEFAULT_MAX_CACHE: &str = "40GB";

impl Config {
    pub fn load() -> Result<Self> {
        let home = home_dir();
        let raw: RawConfig = match std::fs::read_to_string(home.join("config.toml")) {
            Ok(s) => toml::from_str(&s).context("parsing ~/.rux/config.toml")?,
            Err(_) => RawConfig::default(),
        };
        let max = std::env::var("RUX_MAX_CACHE")
            .ok()
            .or(raw.max_cache)
            .unwrap_or_else(|| DEFAULT_MAX_CACHE.to_string());
        let mode = std::env::var("RUX_TARGET_MODE")
            .ok()
            .or(raw.target_mode)
            .map(|m| TargetMode::parse(&m))
            .transpose()?
            .unwrap_or(TargetMode::Shared);
        Ok(Self {
            home,
            max_cache: parse_size(&max)?,
            target_mode: mode,
            sccache: raw.sccache,
        })
    }

    pub fn toolchains(&self) -> PathBuf {
        self.home.join("toolchains")
    }
    pub fn targets(&self) -> PathBuf {
        self.home.join("targets")
    }
    pub fn cache(&self) -> PathBuf {
        self.home.join("cache")
    }
    pub fn downloads(&self) -> PathBuf {
        self.home.join("downloads")
    }
    pub fn default_file(&self) -> PathBuf {
        self.home.join("default")
    }
}

pub fn home_dir() -> PathBuf {
    if let Some(h) = std::env::var_os("RUX_HOME") {
        return h.into();
    }
    let user_home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .unwrap_or_default();
    PathBuf::from(user_home).join(".rux")
}

pub fn parse_size(s: &str) -> Result<u64> {
    let t = s.trim().to_ascii_uppercase();
    let units: [(&str, u64); 8] = [
        ("TB", 1 << 40),
        ("GB", 1 << 30),
        ("MB", 1 << 20),
        ("KB", 1 << 10),
        ("T", 1 << 40),
        ("G", 1 << 30),
        ("M", 1 << 20),
        ("K", 1 << 10),
    ];
    let (num, mult) = units
        .iter()
        .find_map(|(suf, m)| t.strip_suffix(suf).map(|n| (n.trim().to_string(), *m)))
        .unwrap_or_else(|| (t.trim_end_matches('B').trim().to_string(), 1));
    match num.parse::<f64>() {
        Ok(n) if n >= 0.0 => Ok((n * mult as f64) as u64),
        _ => bail!("invalid size '{s}' (examples: 500MB, 40GB)"),
    }
}

pub fn human(b: u64) -> String {
    const KB: f64 = 1024.0;
    let f = b as f64;
    if f >= KB * KB * KB {
        format!("{:.1} GB", f / (KB * KB * KB))
    } else if f >= KB * KB {
        format!("{:.1} MB", f / (KB * KB))
    } else if f >= KB {
        format!("{:.1} KB", f / KB)
    } else {
        format!("{b} B")
    }
}

pub fn short_hash(s: &str) -> String {
    use sha2::{Digest, Sha256};
    let d = Sha256::digest(s.as_bytes());
    d.iter().take(6).map(|b| format!("{b:02x}")).collect()
}

pub fn dir_size(p: &Path) -> u64 {
    walkdir::WalkDir::new(p)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_file())
        .filter_map(|e| e.metadata().ok())
        .map(|m| m.len())
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        assert_eq!(parse_size("1GB").unwrap(), 1 << 30);
        assert_eq!(parse_size("500mb").unwrap(), 500 << 20);
        assert_eq!(parse_size("2 G").unwrap(), 2 << 30);
        assert_eq!(parse_size("1024").unwrap(), 1024);
        assert!(parse_size("lots").is_err());
    }

    #[test]
    fn modes() {
        assert_eq!(TargetMode::parse("Shared").unwrap(), TargetMode::Shared);
        assert!(TargetMode::parse("nope").is_err());
    }

    #[test]
    fn human_sizes() {
        assert_eq!(human(512), "512 B");
        assert_eq!(human(3 << 30), "3.0 GB");
    }
}
