# rux

One CLI for Rust: toolchain management, a size-capped shared cache, and
agent-friendly (`--json`) commands. Think Vite+, but for Rust.

Status: early skeleton.

| Command | Does |
|---|---|
| `rux install <ver>` | Install a toolchain (v0: via rustup) |
| `rux use <ver>` | Pin toolchain in `rust-toolchain.toml` |
| `rux status [--json]` | Cache and toolchain overview |
| `rux gc --max 40GB [--dry-run]` | LRU eviction to a size budget |
| `rux scan <path> [--json]` | Find `target/` dirs and their sizes (read-only) |

Roadmap: built-in toolchain downloader, shared content-addressed artifact
store, `dev/build/test/lint/fmt` wrappers, MCP server.

License: MIT
