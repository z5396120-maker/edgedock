//! `edgedock` — one binary for the board backend.
//!
//! * `edgedock serve`            HTTP + SSE server (default port 3456, `PORT` overrides)
//! * `edgedock mcp`              stdio MCP server for Claude Code / Codex / Antigravity
//! * `edgedock connect`          hook the board into the AI tools on this Mac (`--check`, `--json`)
//! * `edgedock <cli command>`    command-line client (`status`, `report-task`, ...)
//! * `edgedock debug <what>`     run one collector on JSON read from stdin and print the result
//!                               (used by the end-to-end tests; never touches the live board)

mod agent_launch;
mod bus;
mod cli;
mod codex_trust;
mod connect;
mod crew;
mod dispatch;
mod http;
mod links;
mod mcp;
mod orchestrator;
mod open_later;
mod permissions;
mod router;
mod session_sync;
mod store;
mod team;
mod team_rules;
mod telemetry;
mod util;
mod watcher;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match args.first().map(String::as_str) {
        Some("serve") => http::serve(),
        Some("mcp") => mcp::run(),
        Some("statusline") => telemetry::run_statusline(),
        Some("connect") => connect::run(&args[1..]),
        Some("permission-hook") => permissions::run_hook(&args[1..]),
        Some(agent_launch::SUBCOMMAND) => agent_launch::run(),
        Some("debug") => debug(args.get(1).map(String::as_str).unwrap_or("")),
        _ => cli::run(&args),
    };
    std::process::exit(code);
}

/// `edgedock debug telemetry|conclusions|session-sync` — reads a JSON object from stdin:
///
/// * `telemetry`:    the options of `collect_local_telemetry`; prints its result.
/// * `conclusions`:  `{ "path": ..., "max": 16 }`; prints the extracted messages.
/// * `session-sync`: `{ "state": {...}, "options": {...} }`; runs one sync pass on an in-memory
///   store and prints `{ "result": ..., "state": ... }`.
/// * `dispatch-costs`: the options of `compute_v4_dispatch_costs`; prints its result.
/// * `price-factor`:  `{ "model": ..., "provider": ... }`; prints the price factor.
fn debug(what: &str) -> i32 {
    use std::io::Read;
    use util::V;

    let mut raw = String::new();
    if std::io::stdin().read_to_string(&mut raw).is_err() {
        eprintln!("debug: cannot read stdin");
        return 2;
    }
    let input: serde_json::Value = if raw.trim().is_empty() {
        serde_json::json!({})
    } else {
        match serde_json::from_str(&raw) {
            Ok(value) => value,
            Err(err) => {
                eprintln!("debug: invalid JSON on stdin: {err}");
                return 2;
            }
        }
    };
    let output = match what {
        "telemetry" => telemetry::collect_local_telemetry(&input),
        "conclusions" => {
            let max = input.opt_n("max").map(|n| n as usize).unwrap_or(16);
            session_sync::extract_conclusion_messages_from_claude_jsonl(input.s("path"), max)
        }
        "session-sync" => {
            let mut store = store::Store::in_memory(input.at("state").clone());
            let result = session_sync::sync_harness_session_into_store(&mut store, input.at("options"));
            serde_json::json!({ "result": result, "state": store.state })
        }
        "dispatch-costs" => dispatch::compute_v4_dispatch_costs(&input),
        "price-factor" => {
            util::num(dispatch::get_model_price_factor(input.s("model"), input.s("provider")))
        }
        other => {
            eprintln!(
                "debug: unknown target `{other}` \
                 (telemetry | conclusions | session-sync | dispatch-costs | price-factor)"
            );
            return 2;
        }
    };
    println!("{output}");
    0
}
