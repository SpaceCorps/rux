//! Built-in toolchain manager: downloads Rust from static.rust-lang.org,
//! verifies SHA-256 against the channel manifest, and installs into `~/.rux/toolchains/<spec>`.

use crate::config::{human, Config};
use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

const DIST: &str = "https://static.rust-lang.org/dist";
const REQUIRED: &[&str] = &["rustc", "cargo", "rust-std"];
const OPTIONAL: &[&str] = &["clippy-preview", "rustfmt-preview", "rust-analyzer-preview"];

pub fn host_triple() -> String {
    let arch = std::env::consts::ARCH;
    match std::env::consts::OS {
        "macos" => format!("{arch}-apple-darwin"),
        "linux" => format!("{arch}-unknown-linux-gnu"),
        "windows" => format!("{arch}-pc-windows-msvc"),
        os => format!("{arch}-unknown-{os}"),
    }
}

/// A normalized toolchain spec such as `stable`, `1.85.0` or `nightly-2026-01-01`.
pub fn normalize(spec: &str) -> Result<String> {
    let host = host_triple();
    let s = spec.trim();
    let s = s.strip_suffix(&format!("-{host}")).unwrap_or(s);
    if s.is_empty() {
        bail!("empty toolchain name");
    }
    let ok = s
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_');
    if !ok || s.starts_with('.') || s.contains("..") {
        bail!("invalid toolchain name '{spec}'");
    }
    Ok(s.to_string())
}

/// URL of the channel manifest for a normalized spec.
fn manifest_url(spec: &str) -> String {
    for ch in ["nightly", "beta", "stable"] {
        if let Some(date) = spec.strip_prefix(&format!("{ch}-")) {
            if date.len() == 10 && date.as_bytes()[4] == b'-' {
                return format!("{DIST}/{date}/channel-rust-{ch}.toml");
            }
        }
    }
    format!("{DIST}/channel-rust-{spec}.toml")
}

#[derive(Serialize, Deserialize, Default)]
pub struct Installed {
    pub spec: String,
    pub version: String,
    pub date: String,
    pub components: Vec<String>,
}

const INSTALLED_FILE: &str = ".rux-installed.json";
const USED_FILE: &str = ".rux-last-used";

pub fn dir_for(cfg: &Config, spec: &str) -> PathBuf {
    cfg.toolchains().join(spec)
}

pub fn is_installed(cfg: &Config, spec: &str) -> bool {
    dir_for(cfg, spec).join(INSTALLED_FILE).is_file()
}

pub fn read_installed(dir: &Path) -> Option<Installed> {
    serde_json::from_str(&fs::read_to_string(dir.join(INSTALLED_FILE)).ok()?).ok()
}

fn get(url: &str) -> Result<ureq::Response> {
    ureq::get(url)
        .set("User-Agent", concat!("rux/", env!("CARGO_PKG_VERSION")))
        .call()
        .map_err(|e| anyhow!("GET {url}: {e}"))
}

struct Artifact {
    component: String,
    url: String,
    sha256: String,
}

struct Plan {
    version: String,
    date: String,
    artifacts: Vec<Artifact>,
}

fn plan(manifest: &toml::Value, host: &str) -> Result<Plan> {
    let pkg = manifest
        .get("pkg")
        .ok_or_else(|| anyhow!("manifest has no [pkg]"))?;
    let version = pkg
        .get("rustc")
        .and_then(|r| r.get("version"))
        .and_then(|v| v.as_str())
        .unwrap_or("unknown")
        .to_string();
    let date = manifest
        .get("date")
        .and_then(|d| d.as_str())
        .unwrap_or("")
        .to_string();

    let mut artifacts = vec![];
    for name in REQUIRED.iter().chain(OPTIONAL.iter()) {
        let optional = OPTIONAL.contains(name);
        let target = pkg
            .get(*name)
            .and_then(|p| p.get("target"))
            .and_then(|t| t.get(host));
        let entry = target.filter(|t| {
            t.get("available")
                .and_then(|a| a.as_bool())
                .unwrap_or(false)
        });
        match entry {
            Some(t) => {
                let url = t.get("xz_url").and_then(|u| u.as_str());
                let hash = t.get("xz_hash").and_then(|u| u.as_str());
                match (url, hash) {
                    (Some(u), Some(h)) => artifacts.push(Artifact {
                        component: name.to_string(),
                        url: u.to_string(),
                        sha256: h.to_string(),
                    }),
                    _ if optional => eprintln!("rux: skipping {name}: no .tar.xz published"),
                    _ => bail!("{name} has no .tar.xz for {host}"),
                }
            }
            None if optional => {
                eprintln!("rux: skipping {name}: not available for {host} on this channel")
            }
            None => bail!("required component {name} is not available for {host}"),
        }
    }
    Ok(Plan {
        version,
        date,
        artifacts,
    })
}

/// Download to `dest`, hashing while writing. Returns the hex SHA-256.
fn download(url: &str, dest: &Path) -> Result<String> {
    let resp = get(url)?;
    let mut reader = resp.into_reader();
    let mut file =
        fs::File::create(dest).with_context(|| format!("creating {}", dest.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        file.write_all(&buf[..n])?;
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

/// Move every file of `src` into `dst`, merging directories.
fn merge_move(src: &Path, dst: &Path) -> Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let to = dst.join(entry.file_name());
        let ft = entry.file_type()?;
        if ft.is_dir() {
            merge_move(&entry.path(), &to)?;
        } else {
            if to.exists() || to.symlink_metadata().is_ok() {
                fs::remove_file(&to).ok();
            }
            fs::rename(entry.path(), &to)?;
        }
    }
    Ok(())
}

fn extract_component(archive: &Path, staging: &Path, prefix: &Path) -> Result<()> {
    let file = fs::File::open(archive)?;
    let mut tar = tar::Archive::new(xz2::read::XzDecoder::new(file));
    tar.set_preserve_permissions(true);
    fs::create_dir_all(staging)?;
    tar.unpack(staging)
        .with_context(|| format!("extracting {}", archive.display()))?;
    // Tarball layout: <name>-<ver>-<target>/{components, <comp-dir>/...}
    let top = fs::read_dir(staging)?
        .filter_map(|e| e.ok())
        .find(|e| e.path().is_dir())
        .ok_or_else(|| anyhow!("empty archive {}", archive.display()))?
        .path();
    let components =
        fs::read_to_string(top.join("components")).context("archive has no `components` file")?;
    for comp in components.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let dir = top.join(comp);
        if dir.is_dir() {
            merge_move(&dir, prefix)?;
        }
    }
    fs::remove_dir_all(staging).ok();
    Ok(())
}

/// Held while installing; other rux processes wait for it instead of racing.
struct InstallLock(PathBuf);

impl InstallLock {
    fn acquire(cfg: &Config, spec: &str) -> Result<Self> {
        fs::create_dir_all(cfg.toolchains())?;
        let path = cfg.toolchains().join(format!(".{spec}.lock"));
        let started = std::time::Instant::now();
        loop {
            match fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
            {
                Ok(_) => return Ok(Self(path)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    let stale = fs::metadata(&path)
                        .and_then(|m| m.modified())
                        .ok()
                        .and_then(|t| t.elapsed().ok())
                        .map(|d| d.as_secs() > 15 * 60)
                        .unwrap_or(false);
                    if stale || started.elapsed().as_secs() > 20 * 60 {
                        fs::remove_file(&path).ok();
                        continue;
                    }
                    if started.elapsed().as_secs() == 0 {
                        eprintln!("rux: another rux is installing {spec}; waiting");
                    }
                    std::thread::sleep(std::time::Duration::from_millis(500));
                }
                Err(e) => return Err(e.into()),
            }
        }
    }
}

impl Drop for InstallLock {
    fn drop(&mut self) {
        fs::remove_file(&self.0).ok();
    }
}

/// Install `spec`. Re-installing a moving channel (stable/beta/nightly) updates it.
pub fn install(cfg: &Config, spec: &str) -> Result<Installed> {
    let spec = normalize(spec)?;
    let _lock = InstallLock::acquire(cfg, &spec)?;
    let host = host_triple();
    let url = manifest_url(&spec);
    eprintln!("rux: resolving {spec} ({host})");
    let text = get(&url)
        .with_context(|| format!("could not find toolchain '{spec}' (manifest {url})"))?
        .into_string()?;
    let manifest: toml::Value = toml::from_str(&text).context("parsing channel manifest")?;
    let plan = plan(&manifest, &host)?;

    if let Some(cur) = read_installed(&dir_for(cfg, &spec)) {
        if cur.date == plan.date && cur.version == plan.version {
            eprintln!("rux: {spec} is already up to date ({})", plan.version);
            return Ok(cur);
        }
    }

    fs::create_dir_all(cfg.downloads())?;
    let final_dir = dir_for(cfg, &spec);
    let tmp_dir = cfg.toolchains().join(format!(".{spec}.installing"));
    fs::remove_dir_all(&tmp_dir).ok();
    fs::create_dir_all(&tmp_dir)?;

    eprintln!(
        "rux: downloading {} components for rustc {}",
        plan.artifacts.len(),
        plan.version
    );
    let downloads = cfg.downloads();
    let results: Vec<Result<(String, PathBuf)>> = std::thread::scope(|s| {
        let handles: Vec<_> = plan
            .artifacts
            .iter()
            .map(|a| {
                let downloads = &downloads;
                s.spawn(move || -> Result<(String, PathBuf)> {
                    let file =
                        downloads.join(format!("{}-{}.tar.xz", a.component, &a.sha256[..16]));
                    // Reuse a previous complete download if its hash still matches.
                    let reuse =
                        file.is_file() && hash_file(&file).map(|h| h == a.sha256).unwrap_or(false);
                    if !reuse {
                        let got = download(&a.url, &file)?;
                        if got != a.sha256 {
                            fs::remove_file(&file).ok();
                            bail!(
                                "checksum mismatch for {}: expected {}, got {got}",
                                a.component,
                                a.sha256
                            );
                        }
                    }
                    eprintln!(
                        "rux:   verified {} ({})",
                        a.component,
                        human(fs::metadata(&file)?.len())
                    );
                    Ok((a.component.clone(), file))
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| {
                h.join()
                    .unwrap_or_else(|_| Err(anyhow!("download thread panicked")))
            })
            .collect()
    });

    let mut files = vec![];
    for r in results {
        files.push(r?);
    }
    eprintln!("rux: extracting");
    for (comp, file) in &files {
        extract_component(file, &tmp_dir.join(format!(".stage-{comp}")), &tmp_dir)
            .with_context(|| format!("installing {comp}"))?;
    }

    let installed = Installed {
        spec: spec.clone(),
        version: plan.version.clone(),
        date: plan.date.clone(),
        components: files.iter().map(|(c, _)| c.clone()).collect(),
    };
    fs::write(
        tmp_dir.join(INSTALLED_FILE),
        serde_json::to_string_pretty(&installed)?,
    )?;
    fs::write(tmp_dir.join(USED_FILE), b"")?;
    fs::remove_dir_all(&final_dir).ok();
    fs::rename(&tmp_dir, &final_dir)?;
    for (_, file) in files {
        fs::remove_file(file).ok();
    }
    eprintln!("rux: installed {spec} (rustc {})", plan.version);
    Ok(installed)
}

fn hash_file(p: &Path) -> Result<String> {
    let mut f = fs::File::open(p)?;
    let mut h = Sha256::new();
    std::io::copy(&mut f, &mut h)?;
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

pub fn uninstall(cfg: &Config, spec: &str) -> Result<()> {
    let spec = normalize(spec)?;
    let dir = dir_for(cfg, &spec);
    if !dir.is_dir() {
        bail!("toolchain '{spec}' is not installed");
    }
    fs::remove_dir_all(&dir)?;
    println!("removed {spec}");
    Ok(())
}

pub struct Entry {
    pub spec: String,
    pub info: Option<Installed>,
}

pub fn list(cfg: &Config) -> Vec<Entry> {
    let mut v: Vec<Entry> = fs::read_dir(cfg.toolchains())
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok())
        .filter(|e| e.path().is_dir() && !e.file_name().to_string_lossy().starts_with('.'))
        .map(|e| Entry {
            spec: e.file_name().to_string_lossy().into_owned(),
            info: read_installed(&e.path()),
        })
        .collect();
    v.sort_by(|a, b| a.spec.cmp(&b.spec));
    v
}

pub fn global_default(cfg: &Config) -> Option<String> {
    fs::read_to_string(cfg.default_file())
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub fn set_global_default(cfg: &Config, spec: &str) -> Result<()> {
    let spec = normalize(spec)?;
    if !is_installed(cfg, &spec) {
        install(cfg, &spec)?;
    }
    fs::create_dir_all(&cfg.home)?;
    fs::write(cfg.default_file(), format!("{spec}\n"))?;
    println!("default toolchain: {spec}");
    Ok(())
}

/// Where a spec was chosen from, for `rux doctor`.
pub struct Chosen {
    pub spec: String,
    pub source: String,
}

/// Resolution order: RUX_TOOLCHAIN > rust-toolchain(.toml) up the tree > global default > stable.
pub fn choose(cfg: &Config, cwd: &Path) -> Result<Chosen> {
    if let Ok(v) = std::env::var("RUX_TOOLCHAIN") {
        if !v.trim().is_empty() {
            return Ok(Chosen {
                spec: normalize(&v)?,
                source: "RUX_TOOLCHAIN".into(),
            });
        }
    }
    for dir in cwd.ancestors() {
        for name in ["rust-toolchain.toml", "rust-toolchain"] {
            let p = dir.join(name);
            if let Ok(text) = fs::read_to_string(&p) {
                if let Some(ch) = parse_toolchain_file(&text) {
                    return Ok(Chosen {
                        spec: normalize(&ch)?,
                        source: p.display().to_string(),
                    });
                }
            }
        }
    }
    if let Some(d) = global_default(cfg) {
        return Ok(Chosen {
            spec: normalize(&d)?,
            source: "global default".into(),
        });
    }
    Ok(Chosen {
        spec: "stable".into(),
        source: "built-in default".into(),
    })
}

pub fn parse_toolchain_file(text: &str) -> Option<String> {
    let t = text.trim();
    if t.contains('[') {
        let v: toml::Value = toml::from_str(t).ok()?;
        return v
            .get("toolchain")?
            .get("channel")?
            .as_str()
            .map(str::to_string);
    }
    t.lines()
        .next()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
}

pub struct Resolved {
    pub spec: String,
    pub dir: PathBuf,
}

impl Resolved {
    pub fn bin(&self) -> PathBuf {
        self.dir.join("bin")
    }
    pub fn tool(&self, name: &str) -> PathBuf {
        let exe = if cfg!(windows) {
            format!("{name}.exe")
        } else {
            name.to_string()
        };
        self.bin().join(exe)
    }
}

/// Resolve the toolchain for `cwd`, installing it on first use.
pub fn resolve(cfg: &Config, cwd: &Path) -> Result<Resolved> {
    let chosen = choose(cfg, cwd)?;
    if !is_installed(cfg, &chosen.spec) {
        eprintln!(
            "rux: toolchain '{}' (from {}) is not installed; installing",
            chosen.spec, chosen.source
        );
        install(cfg, &chosen.spec)?;
    }
    let dir = dir_for(cfg, &chosen.spec);
    fs::write(dir.join(USED_FILE), b"").ok();
    Ok(Resolved {
        spec: chosen.spec,
        dir,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes() {
        assert_eq!(normalize("stable").unwrap(), "stable");
        assert_eq!(
            normalize(&format!("1.85.0-{}", host_triple())).unwrap(),
            "1.85.0"
        );
        assert!(normalize("../etc").is_err());
        assert!(normalize("a/b").is_err());
        assert!(normalize("").is_err());
    }

    #[test]
    fn manifest_urls() {
        assert_eq!(
            manifest_url("stable"),
            format!("{DIST}/channel-rust-stable.toml")
        );
        assert_eq!(
            manifest_url("1.85.0"),
            format!("{DIST}/channel-rust-1.85.0.toml")
        );
        assert_eq!(
            manifest_url("nightly-2026-01-01"),
            format!("{DIST}/2026-01-01/channel-rust-nightly.toml")
        );
    }

    #[test]
    fn toolchain_files() {
        assert_eq!(
            parse_toolchain_file("[toolchain]\nchannel = \"1.85.0\"\n").as_deref(),
            Some("1.85.0")
        );
        assert_eq!(
            parse_toolchain_file("nightly\n").as_deref(),
            Some("nightly")
        );
        assert_eq!(parse_toolchain_file("[toolchain]\ncomponents=[]\n"), None);
    }

    #[test]
    fn plan_from_manifest() {
        let host = "x86_64-unknown-linux-gnu";
        let text = format!(
            r#"
date = "2026-01-01"
[pkg.rustc]
version = "1.99.0 (abc)"
[pkg.rustc.target.{host}]
available = true
xz_url = "https://x/rustc.tar.xz"
xz_hash = "aa"
[pkg.cargo.target.{host}]
available = true
xz_url = "https://x/cargo.tar.xz"
xz_hash = "bb"
[pkg.rust-std.target.{host}]
available = true
xz_url = "https://x/std.tar.xz"
xz_hash = "cc"
"#
        );
        let m: toml::Value = toml::from_str(&text).unwrap();
        let p = plan(&m, host).unwrap();
        assert_eq!(p.artifacts.len(), 3);
        assert_eq!(p.date, "2026-01-01");
        assert!(plan(&m, "riscv64-unknown-linux-gnu").is_err());
    }
}
