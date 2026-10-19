//! `rux dev`: re-run `cargo check` whenever Rust sources change.

use crate::runner::{self, Ctx, Mode};
use anyhow::Result;
use std::path::Path;
use std::time::{Duration, SystemTime};
use walkdir::WalkDir;

/// (file count, newest mtime) over files that can affect a build.
fn snapshot(root: &Path) -> (usize, SystemTime) {
    let mut count = 0;
    let mut newest = SystemTime::UNIX_EPOCH;
    let walker = WalkDir::new(root).into_iter().filter_entry(|e| {
        let n = e.file_name().to_string_lossy();
        !(e.file_type().is_dir()
            && (n == "target" || n == ".git" || n == "node_modules" || n == ".claude"))
    });
    for e in walker
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_file())
    {
        let name = e.file_name().to_string_lossy();
        let relevant = name.ends_with(".rs")
            || name == "Cargo.toml"
            || name == "Cargo.lock"
            || name == "build.rs";
        if !relevant {
            continue;
        }
        count += 1;
        if let Some(t) = e.metadata().ok().and_then(|m| m.modified().ok()) {
            newest = newest.max(t);
        }
    }
    (count, newest)
}

fn run_once(ctx: &Ctx, extra: &[String]) {
    print!("\x1b[2J\x1b[H");
    eprintln!(
        "rux dev · {} · watching {}\n",
        ctx.tc.spec,
        ctx.root.as_deref().unwrap_or(&ctx.cwd).display()
    );
    match runner::quick_check(ctx, extra, Mode::Human) {
        Ok(r) => {
            eprintln!();
            r.print_summary();
            eprintln!("\nwaiting for changes…");
        }
        Err(e) => eprintln!("rux: {e:#}"),
    }
}

pub fn run(ctx: &Ctx, extra: &[String]) -> Result<i32> {
    let root = ctx.need_project()?.to_path_buf();
    let mut last = snapshot(&root);
    run_once(ctx, extra);
    loop {
        std::thread::sleep(Duration::from_millis(400));
        let now = snapshot(&root);
        if now != last {
            // Debounce: wait until edits stop (editors write several files).
            let mut settled = now;
            loop {
                std::thread::sleep(Duration::from_millis(250));
                let again = snapshot(&root);
                if again == settled {
                    break;
                }
                settled = again;
            }
            run_once(ctx, extra);
            // The build may itself touch files (build.rs); don't loop on our own output.
            last = snapshot(&root);
        }
    }
}
