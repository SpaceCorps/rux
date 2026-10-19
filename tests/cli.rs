//! End-to-end tests of the `rux` binary. Network-dependent tests are `#[ignore]`d:
//! run them with `cargo test -- --ignored`.

use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

fn home(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("rux-it-{name}-{}", std::process::id()));
    std::fs::remove_dir_all(&d).ok();
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn rux(home: &PathBuf, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rux"))
        .args(args)
        .env("RUX_HOME", home)
        .env("RUX_NO_AUTO_GC", "1")
        .output()
        .unwrap()
}

#[test]
fn status_json_on_empty_home() {
    let h = home("status");
    let out = rux(&h, &["status", "--json"]);
    assert!(out.status.success());
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["used_bytes"], 0);
    assert_eq!(v["target_mode"], "shared");
}

#[test]
fn config_file_and_env_override() {
    let h = home("cfg");
    std::fs::write(
        h.join("config.toml"),
        "max_cache = \"5GB\"\ntarget_mode = \"project\"\n",
    )
    .unwrap();
    let v: serde_json::Value =
        serde_json::from_slice(&rux(&h, &["status", "--json"]).stdout).unwrap();
    assert_eq!(v["budget_bytes"], 5u64 << 30);
    assert_eq!(v["target_mode"], "project");
    let out = Command::new(env!("CARGO_BIN_EXE_rux"))
        .args(["status", "--json"])
        .env("RUX_HOME", &h)
        .env("RUX_MAX_CACHE", "1GB")
        .output()
        .unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["budget_bytes"], 1u64 << 30);
}

#[test]
fn bad_config_is_a_clear_error() {
    let h = home("badcfg");
    std::fs::write(h.join("config.toml"), "target_mode = \"sideways\"\n").unwrap();
    let out = rux(&h, &["status"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("invalid target_mode"));
}

#[test]
fn gc_on_empty_store_and_bad_size() {
    let h = home("gc");
    assert!(rux(&h, &["gc", "--dry-run"]).status.success());
    let out = rux(&h, &["gc", "--max", "lots"]);
    assert_eq!(out.status.code(), Some(2));
}

#[test]
fn rejects_path_traversal_toolchain_names() {
    let h = home("trav");
    let out = rux(&h, &["install", "../../etc"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("invalid toolchain name"));
}

#[test]
fn completions_generate() {
    let h = home("comp");
    let out = rux(&h, &["completions", "zsh"]);
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("rux"));
}

#[test]
fn mcp_roundtrip_over_stdio() {
    use std::io::Write;
    let h = home("mcp");
    let mut child = Command::new(env!("CARGO_BIN_EXE_rux"))
        .arg("mcp")
        .env("RUX_HOME", &h)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let stdin = child.stdin.as_mut().unwrap();
        writeln!(
            stdin,
            r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{}}}}"#
        )
        .unwrap();
        writeln!(
            stdin,
            r#"{{"jsonrpc":"2.0","method":"notifications/initialized"}}"#
        )
        .unwrap();
        writeln!(stdin, r#"{{"jsonrpc":"2.0","id":2,"method":"tools/list"}}"#).unwrap();
    }
    let out = child.wait_with_output().unwrap();
    let lines: Vec<serde_json::Value> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 2, "notification must not get a reply");
    assert_eq!(lines[1]["result"]["tools"].as_array().unwrap().len(), 6);
}

#[test]
#[ignore = "downloads a toolchain from static.rust-lang.org"]
fn install_use_check_roundtrip() {
    let h = home("net");
    let proj = h.join("proj");
    std::fs::create_dir_all(proj.join("src")).unwrap();
    std::fs::write(
        proj.join("Cargo.toml"),
        "[package]\nname=\"p\"\nversion=\"0.1.0\"\nedition=\"2021\"\n",
    )
    .unwrap();
    std::fs::write(
        proj.join("src/main.rs"),
        "fn main() { let x: i32 = \"a\"; }\n",
    )
    .unwrap();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_rux"))
            .args(args)
            .current_dir(&proj)
            .env("RUX_HOME", &h)
            .output()
            .unwrap()
    };
    let out = run(&["build", "--json"]);
    assert_eq!(out.status.code(), Some(1));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["ok"], false);
    assert_eq!(v["steps"][0]["diagnostics"][0]["code"], "E0308");
    assert!(
        !proj.join("target").exists(),
        "build output must live in the rux store"
    );
}
