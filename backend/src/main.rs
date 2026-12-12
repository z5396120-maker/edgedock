//! `vibeplan` — one binary for the board backend.
//!
//! * `vibeplan serve`            HTTP + SSE server (default port 3456, `PORT` overrides)
//! * `vibeplan mcp`              stdio MCP server for Claude Code / Codex / Antigravity
//! * `vibeplan <cli command>`    command-line client (`status`, `report-task`, ...)

mod bus;
mod cli;
mod dispatch;
mod http;
mod mcp;
mod orchestrator;
mod router;
mod session_sync;
mod store;
mod telemetry;
mod util;
mod watcher;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match args.first().map(String::as_str) {
        Some("serve") => http::serve(),
        Some("mcp") => mcp::run(),
        _ => cli::run(&args),
    };
    std::process::exit(code);
}
