//! Command-line client (port of `bin/edgedock-cli.mjs`).

use crate::mcp::{
    base_url_from, decode_json_response, encode_uri_component, http_request, HTTP_TIMEOUT,
};
use crate::util::{self, V};
use serde_json::{json, Map, Value};
use std::io::Write;
use std::path::{Component, Path, PathBuf};

const USAGE: &str = r#"Usage: edgedock-cli <command> [options]

Commands:
  status
  init <jsonFile>
  report-task <taskId> [--progress <0-100>] [--status <pending|running|blocked|done>] [--summary "<text>"] [--tokens <n>]
  master-report "<text>" [--kind report|review|decision] [--track <trackId>]
  export-md [outFile]"#;

/// A parsed `--flag`: bare (`true` in the JS) or carrying a string value.
#[derive(Debug, Clone, PartialEq)]
enum Flag {
    Bare,
    Value(String),
}

impl Flag {
    /// JS `String(flag)`.
    fn to_js_string(&self) -> String {
        match self {
            Flag::Bare => "true".to_string(),
            Flag::Value(s) => s.clone(),
        }
    }
}

#[derive(Debug, Default, PartialEq)]
struct Parsed {
    positionals: Vec<String>,
    /// Insertion-ordered; a repeated flag keeps its last value.
    flags: Vec<(String, Flag)>,
}

impl Parsed {
    fn flag(&self, name: &str) -> Option<&Flag> {
        self.flags.iter().find(|(k, _)| k == name).map(|(_, v)| v)
    }
}

fn parse_args(argv: &[String]) -> Parsed {
    let mut out = Parsed::default();
    let set = |flags: &mut Vec<(String, Flag)>, key: &str, value: Flag| {
        match flags.iter_mut().find(|(k, _)| k == key) {
            Some(slot) => slot.1 = value,
            None => flags.push((key.to_string(), value)),
        }
    };
    let mut i = 0;
    while i < argv.len() {
        let arg = &argv[i];
        if let Some(body) = arg.strip_prefix("--") {
            if let Some((key, val)) = body.split_once('=') {
                set(&mut out.flags, key, Flag::Value(val.to_string()));
            } else {
                match argv.get(i + 1) {
                    Some(next) if !next.starts_with("--") => {
                        set(&mut out.flags, body, Flag::Value(next.clone()));
                        i += 1;
                    }
                    _ => set(&mut out.flags, body, Flag::Bare),
                }
            }
        } else {
            out.positionals.push(arg.clone());
        }
        i += 1;
    }
    out
}

/// JS `Number(string)`.
fn js_number(s: &str) -> f64 {
    let t = s.trim();
    if t.is_empty() {
        return 0.0;
    }
    for (prefix, radix) in [("0x", 16), ("0X", 16), ("0o", 8), ("0O", 8), ("0b", 2), ("0B", 2)] {
        if let Some(digits) = t.strip_prefix(prefix) {
            return u64::from_str_radix(digits, radix).map(|n| n as f64).unwrap_or(f64::NAN);
        }
    }
    match t {
        "Infinity" | "+Infinity" => f64::INFINITY,
        "-Infinity" => f64::NEG_INFINITY,
        _ if t.chars().all(|c| c.is_ascii_digit() || "+-.eE".contains(c)) => t.parse().unwrap_or(f64::NAN),
        _ => f64::NAN,
    }
}

/// Node `path.resolve(p)`: absolute, with `.` / `..` folded lexically.
fn resolve_path(p: &str) -> PathBuf {
    let joined = if Path::new(p).is_absolute() {
        PathBuf::from(p)
    } else {
        std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/")).join(p)
    };
    let mut out = PathBuf::from("/");
    for part in joined.components() {
        match part {
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(s) => out.push(s),
            _ => {}
        }
    }
    out
}

/// Node-style message for a failed file operation (`ENOENT: no such file or directory, open '…'`).
fn fs_error(err: &std::io::Error, syscall: &str, path: &Path) -> String {
    let (code, text) = match err.kind() {
        std::io::ErrorKind::NotFound => ("ENOENT", "no such file or directory"),
        std::io::ErrorKind::PermissionDenied => ("EACCES", "permission denied"),
        _ if err.raw_os_error() == Some(21) => {
            return "EISDIR: illegal operation on a directory, read".to_string()
        }
        _ => return err.to_string(),
    };
    format!("{code}: {text}, {syscall} '{}'", path.display())
}

fn out(text: &str) {
    let mut stdout = std::io::stdout().lock();
    let _ = stdout.write_all(text.as_bytes());
    let _ = stdout.flush();
}

fn outln(text: &str) {
    out(&format!("{text}\n"));
}

fn errln(text: &str) {
    let _ = writeln!(std::io::stderr(), "{text}");
}

/// `JSON.stringify(value, null, 2)`.
fn pretty(v: &Value) -> String {
    serde_json::to_string_pretty(v).unwrap_or_else(|_| "null".to_string())
}

fn base_url() -> String {
    match std::env::var("EDGEDOCK_URL").ok().filter(|s| !s.is_empty()) {
        Some(url) => base_url_from(Some(url), true),
        None => crate::util::board_url(),
    }
}

fn request_json(method: &str, route: &str, body: Option<&Value>) -> Result<Value, String> {
    let body = body.map(|b| b.to_string());
    let res = http_request(method, &format!("{}{}", base_url(), route), body.as_deref(), HTTP_TIMEOUT)?;
    decode_json_response(res)
}

fn status_summary(state: &Value) -> Value {
    let active: Vec<&Value> = state.arr("tracks").iter().filter(|t| t.at("status") != "superseded").collect();
    let tasks: Vec<&Value> = state
        .arr("tasks")
        .iter()
        .filter(|t| active.iter().any(|tr| tr.at("id") == t.at("trackId")) && t.at("status") != "cancelled")
        .collect();
    let overall = if tasks.is_empty() {
        0.0
    } else {
        let sum: f64 = tasks
            .iter()
            .map(|t| if t.t("progress") { util::to_num(t.at("progress")) } else { 0.0 })
            .sum();
        (sum / tasks.len() as f64 + 0.5).floor()
    };
    let mut out = Map::new();
    if let Some(name) = state.get("projectName") {
        out.insert("projectName".into(), name.clone());
    }
    out.insert("overallProgressPct".into(), util::num(overall));
    out.insert("tracks".into(), json!(active.len()));
    out.insert("tasks".into(), json!(tasks.len()));
    out.insert("doneTasks".into(), json!(tasks.iter().filter(|t| t.at("status") == "done").count()));
    out.insert("agents".into(), json!(state.arr("agents").len()));
    Value::Object(out)
}

fn report_task_payload(flags: &Parsed) -> Result<Value, String> {
    let empty = |f: &Flag| matches!(f, Flag::Bare) || *f == Flag::Value(String::new());
    let mut payload = Map::new();
    if let Some(f) = flags.flag("progress") {
        if empty(f) {
            return Err("--progress requires a numeric value (0-100)".to_string());
        }
        let p = js_number(&f.to_js_string());
        if !p.is_finite() || !(0.0..=100.0).contains(&p) {
            return Err("--progress must be a number between 0 and 100".to_string());
        }
        payload.insert("progress".into(), util::num(p));
    }
    if let Some(f) = flags.flag("status") {
        if empty(f) {
            return Err("--status requires a value (pending|running|blocked|done)".to_string());
        }
        payload.insert("status".into(), json!(f.to_js_string()));
    }
    if let Some(f) = flags.flag("summary") {
        if *f == Flag::Bare {
            return Err("--summary requires a string value".to_string());
        }
        payload.insert("outputSummary".into(), json!(f.to_js_string()));
    }
    if let Some(f) = flags.flag("tokens") {
        if empty(f) {
            return Err("--tokens requires a non-negative number".to_string());
        }
        let tok = js_number(&f.to_js_string());
        if !tok.is_finite() || tok < 0.0 {
            return Err("--tokens must be a non-negative number".to_string());
        }
        payload.insert("tokensUsed".into(), util::num(tok));
    }
    Ok(Value::Object(payload))
}

fn master_report_payload(content: &str, flags: &Parsed) -> Value {
    let mut payload = Map::new();
    payload.insert("content".into(), json!(content));
    if let Some(f) = flags.flag("kind") {
        payload.insert("kind".into(), json!(f.to_js_string()));
    }
    if let Some(f) = flags.flag("track") {
        payload.insert("relatedTrackId".into(), json!(f.to_js_string()));
    }
    if let Some(f) = flags.flag("toast") {
        payload.insert("pushToast".into(), json!(*f != Flag::Value("false".to_string())));
    }
    Value::Object(payload)
}

fn run_command(command: &str, rest: &[String]) -> Result<(), String> {
    let parsed = parse_args(rest);
    let first = parsed.positionals.first().filter(|s| !s.is_empty());

    match command {
        "status" => {
            let state = request_json("GET", "/api/state", None)?;
            outln(&pretty(&status_summary(&state)));
            Ok(())
        }
        "init" => {
            let json_file = first.ok_or("init requires <jsonFile>")?;
            let resolved = resolve_path(json_file);
            let raw = std::fs::read_to_string(&resolved).map_err(|e| fs_error(&e, "open", &resolved))?;
            let payload: Value = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
            let state = request_json("POST", "/api/workspace/init", Some(&payload))?;
            let name = state.get("projectName").map(crate::mcp::js_string).unwrap_or_else(|| "undefined".into());
            outln(&format!(
                "Initialized workspace \"{}\" ({} tracks, {} tasks)",
                name,
                state.arr("tracks").len(),
                state.arr("tasks").len()
            ));
            Ok(())
        }
        "report-task" => {
            let task_id = first.ok_or("report-task requires <taskId>")?;
            let payload = report_task_payload(&parsed)?;
            let route = format!("/api/tasks/{}/progress", encode_uri_component(task_id));
            let result = request_json("POST", &route, Some(&payload))?;
            outln(&pretty(&result));
            Ok(())
        }
        "master-report" => {
            let content = first.ok_or("master-report requires \"<text>\"")?;
            let payload = master_report_payload(content, &parsed);
            let msg = request_json("POST", "/api/master/report", Some(&payload))?;
            outln(&pretty(&msg));
            Ok(())
        }
        "export-md" => {
            let res = http_request("GET", &format!("{}/api/export?format=md", base_url()), None, HTTP_TIMEOUT)?;
            if !res.ok() {
                return Err(format!("HTTP {}: {}", res.status, res.text));
            }
            match first {
                Some(out_file) => {
                    let resolved = resolve_path(out_file);
                    if let Some(dir) = resolved.parent() {
                        std::fs::create_dir_all(dir).map_err(|e| fs_error(&e, "mkdir", dir))?;
                    }
                    std::fs::write(&resolved, &res.text).map_err(|e| fs_error(&e, "open", &resolved))?;
                    outln(&format!("Exported Markdown to {}", resolved.display()));
                }
                None => out(&res.text),
            }
            Ok(())
        }
        other => Err(format!("Unknown command: {other}")),
    }
}

/// `args` are the arguments after the program name; returns the process exit code.
pub fn run(args: &[String]) -> i32 {
    let command = args.first().map(String::as_str).unwrap_or("");
    if command.is_empty() || command == "--help" || command == "-h" {
        errln(USAGE);
        return if command.is_empty() { 1 } else { 0 };
    }
    match run_command(command, &args[1..]) {
        Ok(()) => 0,
        Err(message) => {
            errln(&format!("[edgedock-cli] Error: {message}"));
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    fn val(s: &str) -> Flag {
        Flag::Value(s.to_string())
    }

    #[test]
    fn cli_parse_args_matches_js() {
        let p = parse_args(&argv(&[
            "task-1", "--status", "running", "--progress=75", "--summary", "all good", "--toast", "--tokens", "12000", "extra",
        ]));
        assert_eq!(p.positionals, ["task-1", "extra"]);
        assert_eq!(p.flag("status"), Some(&val("running")));
        assert_eq!(p.flag("progress"), Some(&val("75")));
        assert_eq!(p.flag("summary"), Some(&val("all good")));
        assert_eq!(p.flag("toast"), Some(&Flag::Bare));
        assert_eq!(p.flag("tokens"), Some(&val("12000")));
        assert_eq!(p.flag("missing"), None);

        // A flag followed by another flag (or nothing) is bare; `=` keeps empty values and later `=`.
        let p = parse_args(&argv(&["--a", "--b", "--c=", "--d=x=y", "--a", "2", "-n", "5", "--e"]));
        assert_eq!(p.flag("a"), Some(&val("2")));
        assert_eq!(p.flag("b"), Some(&Flag::Bare));
        assert_eq!(p.flag("c"), Some(&val("")));
        assert_eq!(p.flag("d"), Some(&val("x=y")));
        assert_eq!(p.flag("e"), Some(&Flag::Bare));
        assert_eq!(p.positionals, ["-n", "5"]);
        // Negative numbers are values, not flags.
        assert_eq!(parse_args(&argv(&["--progress", "-5"])).flag("progress"), Some(&val("-5")));
    }

    #[test]
    fn cli_report_task_payload_validation() {
        let payload = |items: &[&str]| report_task_payload(&parse_args(&argv(items)));
        assert_eq!(
            payload(&["t", "--status", "running", "--progress", "75", "--summary", "ok", "--tokens", "12000"])
                .unwrap()
                .to_string(),
            r#"{"progress":75,"status":"running","outputSummary":"ok","tokensUsed":12000}"#
        );
        assert_eq!(payload(&["t"]).unwrap().to_string(), "{}");
        assert_eq!(payload(&["t", "--progress=12.5", "--summary="]).unwrap().to_string(), r#"{"progress":12.5,"outputSummary":""}"#);
        assert_eq!(payload(&["t", "--progress"]).unwrap_err(), "--progress requires a numeric value (0-100)");
        assert_eq!(payload(&["t", "--progress="]).unwrap_err(), "--progress requires a numeric value (0-100)");
        assert_eq!(payload(&["t", "--progress", "abc"]).unwrap_err(), "--progress must be a number between 0 and 100");
        assert_eq!(payload(&["t", "--progress", "101"]).unwrap_err(), "--progress must be a number between 0 and 100");
        assert_eq!(payload(&["t", "--progress", "-1"]).unwrap_err(), "--progress must be a number between 0 and 100");
        assert_eq!(payload(&["t", "--status"]).unwrap_err(), "--status requires a value (pending|running|blocked|done)");
        assert_eq!(payload(&["t", "--summary"]).unwrap_err(), "--summary requires a string value");
        assert_eq!(payload(&["t", "--tokens"]).unwrap_err(), "--tokens requires a non-negative number");
        assert_eq!(payload(&["t", "--tokens", "-3"]).unwrap_err(), "--tokens must be a non-negative number");
        assert_eq!(payload(&["t", "--tokens", "Infinity"]).unwrap_err(), "--tokens must be a non-negative number");
    }

    #[test]
    fn cli_master_report_payload() {
        let p = parse_args(&argv(&["hello", "--kind", "review", "--track", "track-1", "--toast", "false"]));
        assert_eq!(
            master_report_payload("hello", &p).to_string(),
            r#"{"content":"hello","kind":"review","relatedTrackId":"track-1","pushToast":false}"#
        );
        let p = parse_args(&argv(&["hello", "--toast", "--kind"]));
        assert_eq!(master_report_payload("hello", &p).to_string(), r#"{"content":"hello","kind":"true","pushToast":true}"#);
    }

    #[test]
    fn cli_status_summary_matches_js() {
        let state = json!({
            "projectName": "Demo",
            "tracks": [{"id":"t1","status":"running"},{"id":"t0","status":"superseded"}],
            "tasks": [
                {"trackId":"t1","status":"done","progress":100},
                {"trackId":"t1","status":"running","progress":45},
                {"trackId":"t1","status":"cancelled","progress":0},
                {"trackId":"t0","status":"done","progress":100}
            ],
            "agents": [{}, {}, {}]
        });
        assert_eq!(
            pretty(&status_summary(&state)),
            "{\n  \"projectName\": \"Demo\",\n  \"overallProgressPct\": 73,\n  \"tracks\": 1,\n  \"tasks\": 2,\n  \"doneTasks\": 1,\n  \"agents\": 3\n}"
        );
        assert_eq!(
            status_summary(&json!({})).to_string(),
            r#"{"overallProgressPct":0,"tracks":0,"tasks":0,"doneTasks":0,"agents":0}"#
        );
    }

    #[test]
    fn cli_number_and_path_helpers() {
        assert_eq!(js_number("75"), 75.0);
        assert_eq!(js_number(" 1e2 "), 100.0);
        assert_eq!(js_number("0x10"), 16.0);
        assert!(js_number("abc").is_nan());
        assert!(js_number("nan").is_nan());
        assert!(js_number("inf").is_nan());
        assert!(js_number("12px").is_nan());
        assert_eq!(resolve_path("/a/b/../c/./d/"), PathBuf::from("/a/c/d"));
        assert!(resolve_path("x/y.md").is_absolute());
    }

    #[test]
    fn cli_usage_and_unknown_command_exit_codes() {
        assert_eq!(run(&[]), 1);
        assert_eq!(run(&argv(&["--help"])), 0);
        assert_eq!(run(&argv(&["-h"])), 0);
        assert_eq!(run(&argv(&["bogus"])), 1);
        assert_eq!(run(&argv(&["report-task"])), 1);
        assert_eq!(run(&argv(&["init"])), 1);
        assert_eq!(run(&argv(&["master-report"])), 1);
    }
}
