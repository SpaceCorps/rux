use crate::config::{short_hash, Config, TargetMode};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Topmost `Cargo.toml` with a `[workspace]` above `cwd`, else the nearest `Cargo.toml`.
pub fn workspace_root(cwd: &Path) -> Option<PathBuf> {
    let mut nearest = None;
    for dir in cwd.ancestors() {
        let manifest = dir.join("Cargo.toml");
        if !manifest.is_file() {
            continue;
        }
        if nearest.is_none() {
            nearest = Some(dir.to_path_buf());
        }
        if std::fs::read_to_string(&manifest)
            .map(|s| s.contains("[workspace]"))
            .unwrap_or(false)
        {
            return Some(dir.to_path_buf());
        }
    }
    nearest
}

fn git(root: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8(out.stdout).ok()?.trim().to_string();
    (!s.is_empty()).then_some(s)
}

#[derive(Serialize, Deserialize)]
pub struct TargetMeta {
    pub root: String,
    pub repo: Option<String>,
}

pub const MARKER: &str = ".rux-last-used";
pub const META: &str = ".rux-meta.json";

/// The directory cargo should write build output to, or `None` for `./target`.
pub fn target_dir(cfg: &Config, root: &Path) -> Option<PathBuf> {
    if cfg.target_mode == TargetMode::Local {
        return None;
    }
    let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let name = root
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "root".into());

    if cfg.target_mode == TargetMode::Shared {
        // Same key for every worktree of one repo: common git dir + path inside the checkout.
        let common = git(
            &root,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        );
        let top = git(&root, &["rev-parse", "--show-toplevel"]);
        if let (Some(common), Some(top)) = (common, top) {
            let common = PathBuf::from(common);
            let repo_root = if common.file_name().map(|n| n == ".git").unwrap_or(false) {
                common
                    .parent()
                    .map(Path::to_path_buf)
                    .unwrap_or(common.clone())
            } else {
                common.clone()
            };
            let top = PathBuf::from(top)
                .canonicalize()
                .unwrap_or_else(|_| PathBuf::from("."));
            let rel = root
                .strip_prefix(&top)
                .map(|p| p.display().to_string())
                .unwrap_or_default();
            let repo_name = repo_root
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or(name);
            let key = short_hash(&format!("{}::{}", repo_root.display(), rel));
            return Some(cfg.targets().join(format!("{repo_name}-{key}")));
        }
    }
    Some(cfg.targets().join(format!(
        "{name}-{}",
        short_hash(&root.display().to_string())
    )))
}

/// Create the target dir (if needed) and mark it as used now.
pub fn touch_target(dir: &Path, root: &Path) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    let meta = dir.join(META);
    if !meta.exists() {
        let m = TargetMeta {
            root: root.display().to_string(),
            repo: None,
        };
        std::fs::write(&meta, serde_json::to_string(&m)?)?;
    }
    std::fs::write(dir.join(MARKER), b"")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_workspace_root() {
        let d = std::env::temp_dir().join(format!("rux-ws-{}", std::process::id()));
        let member = d.join("crates/a");
        std::fs::create_dir_all(&member).unwrap();
        std::fs::write(
            d.join("Cargo.toml"),
            "[workspace]\nmembers=[\"crates/a\"]\n",
        )
        .unwrap();
        std::fs::write(member.join("Cargo.toml"), "[package]\nname=\"a\"\n").unwrap();
        assert_eq!(workspace_root(&member).unwrap(), d);
        std::fs::remove_dir_all(&d).unwrap();
    }
}
