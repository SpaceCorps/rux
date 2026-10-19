//! Minimal MCP server (JSON-RPC 2.0, newline-delimited over stdio).

use crate::cache::{self, GcOptions};
use crate::config::Config;
use crate::runner::{self, Ctx, Mode, Report};
use anyhow::Result;
use serde_json::{json, Value};
use std::io::{BufRead, Write};
use std::path::PathBuf;

const DEFAULT_PROTOCOL: &str = "2024-11-05";

fn tools() -> Value {
    let cwd = json!({"type": "string", "description": "Project directory (default: server's working directory)"});
    let args = json!({"type": "array", "items": {"type": "string"}, "description": "Extra arguments passed to cargo"});
    json!([
        {
            "name": "rux_check",
            "description": "Run rustfmt --check and clippy (which type-checks). Returns structured diagnostics (level, code, message, file, line, col).",
            "inputSchema": {"type": "object", "properties": {"cwd": cwd, "args": args, "fix": {"type": "boolean", "description": "Apply rustfmt and clippy fixes"}}}
        },
        {
            "name": "rux_build",
            "description": "cargo build with structured diagnostics. Pass args like [\"--release\"].",
            "inputSchema": {"type": "object", "properties": {"cwd": cwd, "args": args}}
        },
        {
            "name": "rux_test",
            "description": "Run tests (cargo-nextest if installed, else cargo test). Returns pass/fail and the tail of the output.",
            "inputSchema": {"type": "object", "properties": {"cwd": cwd, "args": args}}
        },
        {
            "name": "rux_lint",
            "description": "Run clippy and return structured diagnostics.",
            "inputSchema": {"type": "object", "properties": {"cwd": cwd, "args": args}}
        },
        {
            "name": "rux_status",
            "description": "Show toolchains and build output stored by rux, with sizes and idle time.",
            "inputSchema": {"type": "object", "properties": {}}
        },
        {
            "name": "rux_gc",
            "description": "Evict least-recently-used build output to stay under a size budget (default from config).",
            "inputSchema": {"type": "object", "properties": {
                "max": {"type": "string", "description": "Budget, e.g. 20GB"},
                "dry_run": {"type": "boolean"}
            }}
        }
    ])
}

fn str_args(v: &Value) -> Vec<String> {
    v.get("args")
        .and_then(|a| a.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn cwd_of(v: &Value) -> PathBuf {
    v.get("cwd")
        .and_then(|c| c.as_str())
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_default())
}

fn report_result(r: Result<Report>) -> (Value, bool) {
    match r {
        Ok(rep) => {
            let ok = rep.ok;
            (serde_json::to_value(rep).unwrap_or_default(), ok)
        }
        Err(e) => (json!({"ok": false, "error": format!("{e:#}")}), false),
    }
}

fn call(cfg: &Config, name: &str, args: &Value) -> (Value, bool) {
    let project = |f: &dyn Fn(&Ctx, &[String]) -> Result<Report>| {
        let result = Ctx::new(cfg, &cwd_of(args)).and_then(|ctx| f(&ctx, &str_args(args)));
        report_result(result)
    };
    match name {
        "rux_check" => {
            let fix = args.get("fix").and_then(|f| f.as_bool()).unwrap_or(false);
            project(&|c, a| runner::check(c, fix, a, Mode::Quiet))
        }
        "rux_build" => project(&|c, a| runner::build(c, a, Mode::Quiet)),
        "rux_test" => project(&|c, a| runner::test(c, a, Mode::Quiet)),
        "rux_lint" => project(&|c, a| runner::lint(c, a, Mode::Quiet)),
        "rux_status" => (cache::status_value(cfg), true),
        "rux_gc" => {
            let opts = GcOptions {
                max: args.get("max").and_then(|m| m.as_str()).map(str::to_string),
                dry_run: args
                    .get("dry_run")
                    .and_then(|d| d.as_bool())
                    .unwrap_or(false),
                toolchains: false,
                auto: false,
                quiet: true,
            };
            match cache::gc(cfg, &opts) {
                Ok(r) => (serde_json::to_value(r).unwrap_or_default(), true),
                Err(e) => (json!({"ok": false, "error": format!("{e:#}")}), false),
            }
        }
        other => (
            json!({"ok": false, "error": format!("unknown tool: {other}")}),
            false,
        ),
    }
}

/// Handle one JSON-RPC message. Returns the response, if one is due.
pub fn handle(cfg: &Config, msg: &Value) -> Option<Value> {
    let id = msg.get("id").cloned();
    let method = msg.get("method").and_then(|m| m.as_str()).unwrap_or("");
    let params = msg.get("params").cloned().unwrap_or(json!({}));

    // Notifications (no id) get no response.
    let id = id?;
    let ok = |result: Value| Some(json!({"jsonrpc": "2.0", "id": id, "result": result}));
    let err = |code: i64, message: &str| {
        Some(json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}}))
    };

    match method {
        "initialize" => {
            let version = params
                .get("protocolVersion")
                .and_then(|v| v.as_str())
                .unwrap_or(DEFAULT_PROTOCOL);
            ok(json!({
                "protocolVersion": version,
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "rux", "version": env!("CARGO_PKG_VERSION")}
            }))
        }
        "ping" => ok(json!({})),
        "tools/list" => ok(json!({"tools": tools()})),
        "tools/call" => {
            let name = params.get("name").and_then(|n| n.as_str()).unwrap_or("");
            if !tools()
                .as_array()
                .map(|t| t.iter().any(|x| x["name"] == name))
                .unwrap_or(false)
            {
                return err(-32602, &format!("unknown tool: {name}"));
            }
            let args = params.get("arguments").cloned().unwrap_or(json!({}));
            let (value, success) = call(cfg, name, &args);
            let text = serde_json::to_string(&value).unwrap_or_default();
            ok(json!({"content": [{"type": "text", "text": text}], "isError": !success}))
        }
        _ => err(-32601, &format!("method not found: {method}")),
    }
}

pub fn serve(cfg: &Config) -> Result<()> {
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    for line in stdin.lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let response = match serde_json::from_str::<Value>(&line) {
            Ok(msg) => handle(cfg, &msg),
            Err(_) => Some(
                json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": "parse error"}}),
            ),
        };
        if let Some(r) = response {
            writeln!(stdout, "{r}")?;
            stdout.flush()?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::TargetMode;

    fn cfg() -> Config {
        let home = std::env::temp_dir().join(format!("rux-mcp-{}", std::process::id()));
        Config {
            home,
            max_cache: 1 << 30,
            target_mode: TargetMode::Shared,
            sccache: Some(false),
        }
    }

    #[test]
    fn initialize_and_list() {
        let c = cfg();
        let r = handle(&c, &json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}})).unwrap();
        assert_eq!(r["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(r["result"]["serverInfo"]["name"], "rux");
        let r = handle(&c, &json!({"jsonrpc":"2.0","id":2,"method":"tools/list"})).unwrap();
        let names: Vec<_> = r["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert!(names.contains(&"rux_check") && names.contains(&"rux_gc"));
    }

    #[test]
    fn notifications_get_no_reply_and_unknowns_error() {
        let c = cfg();
        assert!(handle(
            &c,
            &json!({"jsonrpc":"2.0","method":"notifications/initialized"})
        )
        .is_none());
        let r = handle(&c, &json!({"jsonrpc":"2.0","id":3,"method":"nope"})).unwrap();
        assert_eq!(r["error"]["code"], -32601);
        let r = handle(
            &c,
            &json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"rm_rf"}}),
        )
        .unwrap();
        assert_eq!(r["error"]["code"], -32602);
    }

    #[test]
    fn status_tool_works_on_empty_home() {
        let c = cfg();
        let r = handle(&c, &json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"rux_status","arguments":{}}})).unwrap();
        assert_eq!(r["result"]["isError"], false);
    }
}
