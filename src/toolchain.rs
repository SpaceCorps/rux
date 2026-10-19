use anyhow::{bail, Context, Result};
use std::process::Command;

/// v0: delegates installation to rustup. A built-in downloader writing into
/// the rux store is the next milestone.
pub fn install(version: &str) -> Result<()> {
    let status = Command::new("rustup")
        .args(["toolchain", "install", version, "--profile", "minimal"])
        .args(["-c", "clippy", "-c", "rustfmt", "-c", "rust-analyzer"])
        .status()
        .context("rustup not found; built-in installer is not implemented yet")?;
    if !status.success() {
        bail!("rustup failed to install {version}");
    }
    Ok(())
}

/// Pin a toolchain for the current project, installing it if needed.
pub fn pin(version: &str) -> Result<()> {
    install(version)?;
    let contents = format!(
        "[toolchain]\nchannel = \"{version}\"\ncomponents = [\"clippy\", \"rustfmt\", \"rust-analyzer\"]\n"
    );
    std::fs::write("rust-toolchain.toml", contents).context("writing rust-toolchain.toml")?;
    println!("pinned {version} in rust-toolchain.toml");
    Ok(())
}
