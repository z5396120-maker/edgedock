//! stdio MCP server with the five `edgedock_*` tools (port of `bin/edgedock-mcp.mjs`).
//!
//! Newline-delimited JSON-RPC on stdin/stdout. Every tool is a thin client of the board's HTTP
//! API (`EDGEDOCK_URL`, default `http://127.0.0.1:3456`). Two things differ from the Node
//! version on purpose:
//!
//! * the session a plan is tagged with is detected from the launching harness (see
//!   [`session_binding`]) instead of being left for the board to guess from the cwd;
//! * the `instructions` text no longer tells agents to publish a plan for every task.

use crate::util::{self, to_num, truthy, V};
use regex::Regex;
use serde_json::{json, Map, Value};
use std::io::{BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

const DEFAULT_URL: &str = "http://127.0.0.1:3456";
const SUPPORTED_PROTOCOL_VERSIONS: [&str; 2] = ["2025-03-26", "2024-11-05"];
const FALLBACK_PROTOCOL_VERSION: &str = "2024-11-05";

const SERVER_INSTRUCTIONS: &str = concat!(
    "EdgeDock board: http://127.0.0.1:3456/ (or the port the app picked).\n",
    "Rules:\n",
    "1. Align Before Coding (New Features/Tasks): First restate the user's desired outcome in plain, non-technical language, then ask clarifying questions one by one for every unclear point (with recommended options). Do NOT edit code or start execution until all points are clear and confirmed.\n",
    "2. Conclusion-Only: During execution, NEVER output intermediate thinking or process narration; output final conclusions only.\n",
    "3. Auto-Sync: the board tracks this session and its steps by itself; do NOT call edgedock_* just to report progress. Call them only to: ask the human for a decision (needs_input: step status:\"blocked\" + report + reportKind:\"decision\", then poll edgedock_state); hand in the final report for review (report + reportKind:\"review\"); coordinate real sub-agents / edgedock_bus; or when the user explicitly asks.\n",
    "4. Save Tokens, Cache-Aware Dispatch & Balance Quotas: follow routing.disp.act (\"solo\" keeps hot cache in Master; \"spawn_*\" dispatches Sub-Agent by difficulty); if routing.bal=true, prefer routing.pick / routing.peer to balance quotas.\n",
    "5. If you publish a plan: edgedock_start_plan once with real master(name,model) & sourceClient; omit replaceWorkspace (auto-isolates concurrent main tasks by session/cwd); steps[].agent/org[] only for real sub-agents.\n",
    "6. Low-token updates: batch updates[]; scale 0%/15%/50%/80%/100%; summary<=40 chars.\n",
    "7. Peers in your folder: edgedock_crew.",
);

const PROMPT_DESCRIPTION: &str =
    "新功能先通俗复述并逐项澄清需求，确认后按低 Token 量化进度（0/15/50/80/100%）执行";

/// Tool list exactly as the Node server advertised it (names, descriptions, schemas, key order).
const TOOLS_JSON: &str = r#"[
  {
    "name": "edgedock_start_plan",
    "description": "Publish plan steps.",
    "inputSchema": {
      "type": "object",
      "required": ["planTitle", "steps"],
      "properties": {
        "planTitle": { "type": "string" },
        "steps": {
          "type": "array",
          "minItems": 1,
          "items": {
            "type": "object",
            "required": ["title"],
            "properties": {
              "title": { "type": "string" },
              "dept": { "type": "string", "enum": ["execution", "review"] },
              "agent": { "type": "string" }
            }
          }
        },
        "projectName": { "type": "string" },
        "sourceClient": { "type": "string" },
        "master": {
          "type": "object",
          "properties": { "name": { "type": "string" }, "model": { "type": "string" } }
        },
        "org": {
          "type": "array",
          "items": {
            "type": "object",
            "required": ["dept"],
            "properties": {
              "dept": { "type": "string" },
              "kind": { "type": "string" },
              "agents": { "type": "array", "items": { "type": "object" } }
            }
          }
        },
        "replaceWorkspace": { "type": "boolean" }
      }
    }
  },
  {
    "name": "edgedock_update",
    "description": "Update tasks/agents/report. Scale:0|15|50|80|100.",
    "inputSchema": {
      "type": "object",
      "properties": {
        "taskId": { "type": "string" },
        "status": { "type": "string", "enum": ["pending", "running", "blocked", "done"] },
        "progress": { "type": "number", "minimum": 0, "maximum": 100 },
        "summary": { "type": "string" },
        "updates": {
          "type": "array",
          "items": {
            "type": "object",
            "required": ["taskId"],
            "properties": {
              "taskId": { "type": "string" },
              "status": { "type": "string", "enum": ["pending", "running", "blocked", "done"] },
              "progress": { "type": "number", "minimum": 0, "maximum": 100 },
              "summary": { "type": "string" }
            }
          }
        },
        "trackId": { "type": "string" },
        "addTask": {
          "type": "object",
          "required": ["title"],
          "properties": {
            "title": { "type": "string" },
            "dept": { "type": "string", "enum": ["execution", "review"] },
            "agent": { "type": "string" }
          }
        },
        "report": { "type": "string" },
        "reportKind": { "type": "string", "enum": ["report", "decision", "review"] },
        "options": { "type": "array", "items": { "type": "string" } },
        "closeAgents": { "type": "array", "items": { "type": "string" } },
        "reopenAgents": { "type": "array", "items": { "type": "string" } },
        "watch": { "type": "object" }
      }
    }
  },
  {
    "name": "edgedock_fork_plan",
    "description": "Fork track to new version.",
    "inputSchema": {
      "type": "object",
      "required": ["trackId", "title", "reason", "tasks"],
      "properties": {
        "trackId": { "type": "string" },
        "title": { "type": "string" },
        "reason": { "type": "string" },
        "tasks": {
          "type": "array",
          "minItems": 1,
          "items": {
            "type": "object",
            "required": ["title"],
            "properties": {
              "title": { "type": "string" },
              "agent": { "type": "string" }
            }
          }
        }
      }
    }
  },
  {
    "name": "edgedock_state",
    "description": "Get state, poll reply, or export md.",
    "inputSchema": {
      "type": "object",
      "properties": {
        "trackId": { "type": "string" },
        "waitSeconds": { "type": "number", "minimum": 0, "maximum": 25 },
        "format": { "type": "string", "enum": ["json", "md"] }
      }
    }
  },
  {
    "name": "edgedock_bus",
    "description": "Cross-agent messaging between claude, codex, gemini (send/inbox/list; wake:true invokes target CLI).",
    "inputSchema": {
      "type": "object",
      "required": ["action"],
      "properties": {
        "action": { "type": "string", "enum": ["send", "inbox", "list"] },
        "from": { "type": "string" },
        "to": { "type": "string" },
        "content": { "type": "string" },
        "kind": { "type": "string", "enum": ["chat", "handoff", "review", "reply"] },
        "peer": { "type": "string" },
        "wake": { "type": "boolean" },
        "waitSeconds": { "type": "number", "minimum": 0, "maximum": 60 },
        "cwd": { "type": "string" },
        "trackId": { "type": "string" }
      }
    }
  },
  {
    "name": "edgedock_team",
    "description": "Team up with other agents, each in its own session and app. Use when the user asks to bring in another agent or model (your own kind too). start (you lead): members [{provider: codex|claude|antigravity, brief, effort?, permission? (never above yours; default yours), model?}], mode split|solo|race. wait: blocks until members message you or need approval. approve: answer a member's request (requestId, behavior, reason). send: talk to lead/a member/all. status, finish.",
    "inputSchema": {
      "type": "object",
      "required": ["action"],
      "properties": {
        "action": { "type": "string", "enum": ["start", "wait", "approve", "send", "status", "finish"] },
        "teamId": { "type": "string" },
        "title": { "type": "string" },
        "mode": { "type": "string", "enum": ["split", "solo", "race"] },
        "members": {
          "type": "array",
          "items": {
            "type": "object",
            "required": ["provider", "brief"],
            "properties": {
              "provider": { "type": "string" },
              "brief": { "type": "string" },
              "effort": { "type": "string", "enum": ["low", "medium", "high", "xhigh", "max"] },
              "permission": { "type": "string", "enum": ["ask", "edits", "auto"] },
              "model": { "type": "string" }
            }
          }
        },
        "from": { "type": "string" },
        "to": { "type": "string" },
        "content": { "type": "string" },
        "requestId": { "type": "string" },
        "behavior": { "type": "string", "enum": ["allow", "deny"] },
        "reason": { "type": "string" },
        "sourceClient": { "type": "string" }
      }
    }
  },
  {
    "name": "edgedock_crew",
    "description": "The other sessions (any app) working in your project folder now. list: who and their roles. role: say your current role (e.g. 执行/评审/等同事/汇总) + doing (<=20 chars) + waitingOn (session id). send: hand something to one (to: its sessionId) or all; kind msg|review|report.",
    "inputSchema": {
      "type": "object",
      "required": ["action"],
      "properties": {
        "action": { "type": "string", "enum": ["list", "role", "send"] },
        "role": { "type": "string" },
        "doing": { "type": "string" },
        "waitingOn": { "type": "string" },
        "to": { "type": "string" },
        "content": { "type": "string" },
        "kind": { "type": "string", "enum": ["msg", "review", "report"] },
        "label": { "type": "string" },
        "sourceClient": { "type": "string" }
      }
    }
  }
]"#;

fn tools() -> &'static Value {
    static TOOLS: OnceLock<Value> = OnceLock::new();
    TOOLS.get_or_init(|| serde_json::from_str(TOOLS_JSON).unwrap_or_else(|_| json!([])))
}

fn prompts() -> Value {
    json!([{
        "name": "edgedock_execute",
        "description": PROMPT_DESCRIPTION,
        "arguments": [{ "name": "task", "description": "工程任务描述", "required": false }],
    }])
}

// ───────────────────────────── JS-flavoured helpers (shared with the CLI) ─────────────────────────────

/// `process.env[name] || fallback`, minus trailing slashes (`all` = `/\/+$/`, else `/\/$/`).
pub(crate) fn base_url_from(raw: Option<String>, all: bool) -> String {
    let url = raw.filter(|s| !s.is_empty()).unwrap_or_else(|| DEFAULT_URL.to_string());
    if all {
        url.trim_end_matches('/').to_string()
    } else {
        url.strip_suffix('/').map(str::to_string).unwrap_or(url)
    }
}

/// `EDGEDOCK_URL` when set, else wherever the local board says it is listening (it may have
/// had to take another port, or start after this process did).
fn base_url() -> String {
    match std::env::var("EDGEDOCK_URL").ok().filter(|s| !s.is_empty()) {
        Some(url) => base_url_from(Some(url), false),
        None => util::board_url(),
    }
}

/// Rewrites whole-number floats as integers so `1.0` serialises as `1`, like `JSON.stringify`.
pub(crate) fn js_norm(v: &mut Value) {
    match v {
        Value::Number(n) if n.is_f64() => {
            if let Some(f) = n.as_f64() {
                *v = util::num(f);
            }
        }
        Value::Array(a) => a.iter_mut().for_each(js_norm),
        Value::Object(o) => o.values_mut().for_each(js_norm),
        _ => {}
    }
}

/// JS `String(value)`.
pub(crate) fn js_string(v: &Value) -> String {
    match v {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        Value::Array(a) => a
            .iter()
            .map(|x| if x.is_null() { String::new() } else { js_string(x) })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".to_string(),
    }
}

/// JS template interpolation of a possibly-missing value (`undefined` when absent).
fn js_string_opt(v: Option<&Value>) -> String {
    v.map(js_string).unwrap_or_else(|| "undefined".to_string())
}

/// JS `encodeURIComponent`.
pub(crate) fn encode_uri_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// JS `String.prototype.trim` (also strips a BOM, which Rust's `trim` leaves alone).
fn js_trim(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
}

/// `a || b` over possibly-missing values.
fn or<'a>(a: Option<&'a Value>, b: Option<&'a Value>) -> Option<&'a Value> {
    match a {
        Some(v) if truthy(v) => a,
        _ => b,
    }
}

/// `a ?? b` over possibly-missing values.
fn nullish<'a>(a: Option<&'a Value>, b: Option<&'a Value>) -> Option<&'a Value> {
    match a {
        Some(v) if !v.is_null() => a,
        _ => b,
    }
}

/// Sets `key` unless the value is `undefined` (mirrors how `JSON.stringify` drops such keys).
fn put(map: &mut Map<String, Value>, key: &str, value: Option<&Value>) {
    if let Some(v) = value {
        map.insert(key.to_string(), v.clone());
    }
}

/// `value || null`.
fn or_null(v: &Value) -> Value {
    if truthy(v) {
        v.clone()
    } else {
        Value::Null
    }
}

fn is_truthy(v: Option<&Value>) -> bool {
    v.map(truthy).unwrap_or(false)
}

// ───────────────────────────── HTTP ─────────────────────────────

pub(crate) struct HttpResponse {
    pub status: u16,
    pub text: String,
}

impl HttpResponse {
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

/// Default budget for one board call; long-poll routes pass their own.
pub(crate) const HTTP_TIMEOUT: Duration = Duration::from_secs(60);

fn agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(10))
            .max_idle_connections(0)
            .build()
    })
}

/// One HTTP exchange. Transport failures surface as `fetch failed`, the message Node's `fetch`
/// produced. No `Origin` header is ever sent.
pub(crate) fn http_request(
    method: &str,
    url: &str,
    body: Option<&str>,
    timeout: Duration,
) -> Result<HttpResponse, String> {
    let req = agent().request(method, url).timeout(timeout);
    let res = match body {
        Some(b) => req.set("Content-Type", "application/json").send_string(b),
        None => req.call(),
    };
    let res = match res {
        Ok(r) => r,
        Err(ureq::Error::Status(_, r)) => r,
        Err(_) => return Err("fetch failed".to_string()),
    };
    let status = res.status();
    let mut bytes = Vec::new();
    res.into_reader()
        .read_to_end(&mut bytes)
        .map_err(|_| "fetch failed".to_string())?;
    Ok(HttpResponse { status, text: String::from_utf8_lossy(&bytes).into_owned() })
}

/// Shared `text → data` / error mapping of the JS `apiJson` / `requestJson`.
pub(crate) fn decode_json_response(res: HttpResponse) -> Result<Value, String> {
    let mut data = if res.text.is_empty() {
        json!({})
    } else {
        serde_json::from_str::<Value>(&res.text).unwrap_or_else(|_| json!({ "raw": res.text }))
    };
    js_norm(&mut data);
    if !res.ok() {
        let err = data.at("error");
        return Err(if truthy(err) {
            js_string(err)
        } else {
            format!("HTTP {}: {}", res.status, res.text)
        });
    }
    Ok(data)
}

fn probe_server() -> bool {
    let explicit = std::env::var("EDGEDOCK_URL").ok().filter(|s| !s.is_empty()).is_some();
    if explicit {
        return matches!(
            http_request("GET", &format!("{}/api/state", base_url()), None, Duration::from_millis(800)),
            Ok(r) if r.ok()
        );
    }
    // Our own board, on this data folder: not whatever else answers on that port now.
    let Ok(res) = http_request("GET", &format!("{}/api/whoami", base_url()), None, Duration::from_millis(800)) else {
        return false;
    };
    if !res.ok() {
        return false;
    }
    let Ok(v) = decode_json_response(res) else { return false };
    let want = util::data_dir();
    let want = want.canonicalize().unwrap_or(want);
    v.get("app").and_then(Value::as_str) == Some("edgedock")
        && v.get("dataDir").and_then(Value::as_str).map(std::path::PathBuf::from) == Some(want)
}

/// `new URL(url)` reduced to what the auto-start rule needs: `(hostname, port)`, with the
/// scheme's default port reported as `""` like the WHATWG parser does.
fn parse_host_port(url: &str) -> Option<(String, String)> {
    let (scheme, rest) = url.split_once(':')?;
    let mut chars = scheme.chars();
    if !chars.next().map(|c| c.is_ascii_alphabetic()).unwrap_or(false)
        || !chars.all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))
    {
        return None;
    }
    let scheme = scheme.to_ascii_lowercase();
    let Some(rest) = rest.strip_prefix("//") else {
        // Opaque URL such as `localhost:3456` (scheme `localhost:`): parses, but has no host.
        return Some((String::new(), String::new()));
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let hostport = authority.rsplit_once('@').map(|(_, h)| h).unwrap_or(authority);
    let (host, port) = if hostport.starts_with('[') {
        let end = hostport.find(']')?;
        (&hostport[..=end], hostport[end + 1..].strip_prefix(':').unwrap_or(""))
    } else {
        hostport.rsplit_once(':').unwrap_or((hostport, ""))
    };
    if host.is_empty() || !port.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let port = port.trim_start_matches('0');
    let default = match scheme.as_str() {
        "http" | "ws" => "80",
        "https" | "wss" => "443",
        _ => "",
    };
    let port = if port == default { "" } else { port };
    Some((host.to_ascii_lowercase(), port.to_string()))
}

/// Auto-start is only allowed for the default local board.
fn is_local_3456(url: &str) -> Result<bool, String> {
    let (host, port) = parse_host_port(url).ok_or_else(|| format!("Invalid EDGEDOCK_URL: {url}"))?;
    Ok((host == "127.0.0.1" || host == "localhost") && (port.is_empty() || port == "3456"))
}

fn spawn_board() -> Result<(), String> {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    let data_dir = util::data_dir();
    let root = if util::is_bundled() { data_dir.clone() } else { util::project_root() };
    std::fs::create_dir_all(&data_dir).map_err(|e| e.to_string())?;
    let log = std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(data_dir.join("edgedock.log"))
        .map_err(|e| e.to_string())?;
    let log_err = log.try_clone().map_err(|e| e.to_string())?;
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut child = Command::new(exe)
        .arg("serve")
        .current_dir(&root)
        .stdin(Stdio::null())
        .stdout(log)
        .stderr(log_err)
        .process_group(0)
        .spawn()
        .map_err(|e| e.to_string())?;
    // Reap it if it exits while we are still alive; it outlives us otherwise.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

fn ensure_server_running() -> Result<(), String> {
    if probe_server() {
        return Ok(());
    }
    // The local board may be started from here; an explicit other address may not.
    let explicit = std::env::var("EDGEDOCK_URL").ok().filter(|s| !s.is_empty());
    if explicit.is_some() && !is_local_3456(&base_url())? {
        return Err(format!("EdgeDock server unreachable at {}", base_url()));
    }

    // One starter at a time: concurrent tool calls must not launch two boards.
    static STARTING: Mutex<()> = Mutex::new(());
    let _guard = STARTING.lock().unwrap_or_else(|e| e.into_inner());
    if probe_server() {
        return Ok(());
    }
    spawn_board()?;
    for _ in 0..20 {
        std::thread::sleep(Duration::from_millis(200));
        if probe_server() {
            return Ok(());
        }
    }
    Err(format!("Timed out waiting for EdgeDock server at {}", base_url()))
}

fn api_json_with(method: &str, route: &str, body: Option<&Value>, timeout: Duration) -> Result<Value, String> {
    ensure_server_running()?;
    let body = body.map(|b| b.to_string());
    let res = http_request(method, &format!("{}{}", base_url(), route), body.as_deref(), timeout)?;
    decode_json_response(res)
}

fn api_json(method: &str, route: &str, body: Option<&Value>) -> Result<Value, String> {
    api_json_with(method, route, body, HTTP_TIMEOUT)
}

fn api_text(route: &str) -> Result<String, String> {
    ensure_server_running()?;
    let res = http_request("GET", &format!("{}{}", base_url(), route), None, HTTP_TIMEOUT)?;
    if !res.ok() {
        return Err(format!("HTTP {}: {}", res.status, res.text));
    }
    Ok(res.text)
}

/// Read budget for a route the server may hold open for `waitSeconds` (capped at `cap`).
fn long_poll_timeout(wait_seconds: Option<&Value>, cap: f64, slack_secs: u64) -> Duration {
    let wait = wait_seconds.map(to_num).filter(|f| f.is_finite()).unwrap_or(0.0).clamp(0.0, cap);
    Duration::from_secs(wait.ceil() as u64 + slack_secs)
}

// ───────────────────────────── Session binding ─────────────────────────────

fn uuid_re() -> &'static str {
    r"[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}"
}

fn is_uuid(s: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(&format!("^{}$", uuid_re())).unwrap()).is_match(s)
}

fn is_shell_command(cmd: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^-?(\S*/)?(ba|z|da|fi|k|tc|c)?sh(\s|$)").unwrap()).is_match(cmd)
}

/// Is this process command line a Claude Code CLI (not a shell that merely mentions it)?
fn is_claude_command(cmd: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"(?i)(^|/)claude(\.exe)?(\s|$)|claude-code/cli\.js(\s|$)").unwrap()
    });
    !is_shell_command(cmd) && re.is_match(cmd)
}

/// Is this process another agent harness (Codex, Antigravity)? Their MCP children must never be
/// bound to a Claude session that happens to sit further up the process tree.
fn is_foreign_harness_command(cmd: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(concat!(
            r"(?i)^(\S*/)?(open)?codex([\s(.-]|$)",
            r"|^\S*(node|bun)(\.exe)?\s+\S*codex",
            r"|^\S*/Antigravity\.app/",
            r"|^\S*antigravity\S*/language_server",
        ))
        .unwrap()
    });
    !is_shell_command(cmd) && re.is_match(cmd)
}

/// The session id a `claude` command line pins: `--session-id=<uuid>` / `--session-id <uuid>`,
/// else `--resume <uuid>` / `--resume=<uuid>` / `-r <uuid>` (unless `--fork-session` gives the
/// resumed conversation a fresh id). `None` for anything that is not a Claude command line.
fn session_id_from_command(cmd: &str) -> Option<String> {
    static SID: OnceLock<Regex> = OnceLock::new();
    static RESUME: OnceLock<Regex> = OnceLock::new();
    if !is_claude_command(cmd) {
        return None;
    }
    let sid = SID.get_or_init(|| {
        Regex::new(&format!(r"(?:^|\s)--session-id(?:=|\s+)({})(?:\s|$)", uuid_re())).unwrap()
    });
    if let Some(c) = sid.captures(cmd) {
        return Some(c[1].to_ascii_lowercase());
    }
    if cmd.split_whitespace().any(|a| a == "--fork-session") {
        return None;
    }
    let resume = RESUME.get_or_init(|| {
        Regex::new(&format!(r"(?:^|\s)(?:--resume(?:=|\s+)|-r\s+)({})(?:\s|$)", uuid_re())).unwrap()
    });
    resume.captures(cmd).map(|c| c[1].to_ascii_lowercase())
}

/// `sessionId` of the `~/.claude/sessions/*.json` entry whose `pid` is `pid` — the very record
/// the board's auto-discovery reads, so it also follows `/clear` and resumed conversations.
fn session_id_from_sessions_dir(dir: &Path, pid: u32) -> Option<String> {
    let read = |path: PathBuf| -> Option<String> {
        let v: Value = serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
        if to_num(v.at("pid")) != pid as f64 {
            return None;
        }
        let sid = v.at("sessionId");
        truthy(sid).then(|| js_string(sid))
    };
    if let Some(id) = read(dir.join(format!("{pid}.json"))) {
        return Some(id);
    }
    let entries = std::fs::read_dir(dir).ok()?;
    entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().map(|x| x == "json").unwrap_or(false))
        .take(500)
        .find_map(read)
}

fn claude_sessions_dir() -> PathBuf {
    util::home_dir().join(".claude").join("sessions")
}

/// `(ppid, command line)` of a process.
fn ps_lookup(pid: u32) -> Option<(u32, String)> {
    let bin = if Path::new("/bin/ps").exists() { "/bin/ps" } else { "ps" };
    let out = std::process::Command::new(bin)
        .args(["-o", "ppid=,command=", "-p", &pid.to_string()])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    parse_ps_line(&String::from_utf8_lossy(&out.stdout))
}

fn parse_ps_line(out: &str) -> Option<(u32, String)> {
    let line = out.lines().map(str::trim).find(|l| !l.is_empty())?;
    let (ppid, cmd) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
    Some((ppid.parse().ok()?, cmd.trim().to_string()))
}

#[derive(Debug, Clone, PartialEq)]
enum Harness {
    /// Nearest Claude Code ancestor, plus the id pinned on its command line (if any).
    Claude { pid: u32, command_id: Option<String> },
    /// Launched by Codex / Antigravity: no per-conversation id is observable from here.
    Foreign,
    Unknown,
}

/// Walks up from `start` (our parent), nearest ancestor first.
fn detect_harness(start: u32, lookup: &dyn Fn(u32) -> Option<(u32, String)>, sessions_dir: &Path) -> Harness {
    let mut pid = start;
    for _ in 0..16 {
        if pid <= 1 {
            break;
        }
        let Some((ppid, cmd)) = lookup(pid) else { break };
        if is_claude_command(&cmd) {
            let command_id = session_id_from_command(&cmd);
            if command_id.is_some() || session_id_from_sessions_dir(sessions_dir, pid).is_some() {
                return Harness::Claude { pid, command_id };
            }
        } else if is_foreign_harness_command(&cmd) {
            return Harness::Foreign;
        }
        if ppid == pid {
            break;
        }
        pid = ppid;
    }
    Harness::Unknown
}

/// What a plan is tagged with: `(sessionKey, sessionId)`.
#[derive(Debug, Clone, PartialEq)]
struct Binding {
    key: String,
    id: Option<String>,
}

/// Explicit environment, exactly as the Node server read it, except that a Codex id is sent in
/// the `codex-<id>` form the board's auto-discovery uses for Codex sessions.
fn binding_from_env(get: &dyn Fn(&str) -> Option<String>) -> Option<Binding> {
    let var = |name: &str| get(name).filter(|s| !s.is_empty());
    let (key_override, claude, codex) =
        (var("EDGEDOCK_SESSION_KEY"), var("CLAUDE_SESSION_ID"), var("CODEX_SESSION_ID"));
    let key = key_override.or_else(|| claude.clone()).or_else(|| codex.clone())?;
    let id = claude.or_else(|| {
        codex.map(|c| if c.starts_with("codex-") { c } else { format!("codex-{c}") })
    });
    Some(Binding { key, id })
}

fn radix36(mut n: u64) -> String {
    if n == 0 {
        return "0".to_string();
    }
    let mut out = Vec::new();
    while n > 0 {
        out.push(b"0123456789abcdefghijklmnopqrstuvwxyz"[(n % 36) as usize]);
        n /= 36;
    }
    out.reverse();
    String::from_utf8(out).unwrap_or_default()
}

/// Per-process facts fixed at startup (cheap: no subprocesses, no file reads).
struct Startup {
    env_binding: Option<Binding>,
    fallback_key: String,
    cwd: String,
}

fn startup() -> &'static Startup {
    static S: OnceLock<Startup> = OnceLock::new();
    S.get_or_init(|| Startup {
        env_binding: binding_from_env(&|k| std::env::var(k).ok()),
        fallback_key: format!("mcp-{}-{}", std::process::id(), radix36(util::now_ms().max(0) as u64)),
        cwd: std::env::current_dir()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default(),
    })
}

/// Resolves the session this MCP process belongs to. Order:
/// 1. explicit env (`EDGEDOCK_SESSION_KEY`, `CLAUDE_SESSION_ID`, `CODEX_SESSION_ID`);
/// 2. the nearest Claude Code ancestor process: its `~/.claude/sessions` record, else the
///    `--session-id` / `--resume` on its command line;
/// 3. `CLAUDE_CODE_SESSION_ID`, unless we were launched by another harness;
/// 4. the old heuristic: a per-process key and no id (the board then matches by cwd).
///
/// The process walk runs once, on first use; only the small session record is re-read, so a
/// `/clear` in the same Claude process is followed.
fn session_binding() -> Binding {
    let st = startup();
    if let Some(b) = &st.env_binding {
        return b.clone();
    }
    static HARNESS: OnceLock<Harness> = OnceLock::new();
    let harness = HARNESS.get_or_init(|| {
        detect_harness(std::os::unix::process::parent_id(), &ps_lookup, &claude_sessions_dir())
    });
    let id = match harness {
        Harness::Claude { pid, command_id } => {
            session_id_from_sessions_dir(&claude_sessions_dir(), *pid).or_else(|| command_id.clone())
        }
        _ => None,
    };
    let id = id.or_else(|| {
        if *harness == Harness::Foreign {
            return None;
        }
        std::env::var("CLAUDE_CODE_SESSION_ID").ok().filter(|s| is_uuid(s)).map(|s| s.to_ascii_lowercase())
    });
    match id {
        Some(id) => Binding { key: id.clone(), id: Some(id) },
        None => Binding { key: st.fallback_key.clone(), id: None },
    }
}

/// `{ ...args, sessionKey, sessionId?, cwd }` for `/api/plans/quick-start`.
fn enrich_plan_args(args: &Value, binding: &Binding, cwd: &str) -> Value {
    let mut out = args.as_object().cloned().unwrap_or_default();
    if !is_truthy(args.get("sessionKey")) {
        out.insert("sessionKey".to_string(), json!(binding.key));
    }
    if !is_truthy(args.get("sessionId")) {
        match &binding.id {
            Some(id) => {
                out.insert("sessionId".to_string(), json!(id));
            }
            None => {
                out.shift_remove("sessionId");
            }
        }
    }
    if !is_truthy(args.get("cwd")) {
        out.insert("cwd".to_string(), json!(cwd));
    }
    Value::Object(out)
}

// ───────────────────────────── Tools ─────────────────────────────

/// Track bound by the last successful `edgedock_start_plan` of this process.
static BOUND_TRACK_ID: Mutex<Option<Value>> = Mutex::new(None);

fn bound_track_id() -> Value {
    BOUND_TRACK_ID.lock().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or(Value::Null)
}

fn bind_track(id: &Value) {
    if truthy(id) {
        *BOUND_TRACK_ID.lock().unwrap_or_else(|e| e.into_inner()) = Some(id.clone());
    }
}

enum ToolOutput {
    Json(Value),
    Text(String),
}

fn summarize_state(state: &Value) -> Map<String, Value> {
    let mut out = Map::new();
    out.insert("url".into(), json!(format!("{}/", base_url())));
    put(&mut out, "project", state.get("projectName"));
    let tracks: Vec<Value> = state
        .arr("tracks")
        .iter()
        .filter(|t| t.at("status") != "superseded")
        .map(|tr| {
            let mut tasks: Vec<&Value> =
                state.arr("tasks").iter().filter(|t| t.at("trackId") == tr.at("id")).collect();
            tasks.sort_by(|a, b| a.n("order").partial_cmp(&b.n("order")).unwrap_or(std::cmp::Ordering::Equal));
            let tasks: Vec<Value> = tasks
                .into_iter()
                .map(|t| {
                    let mut m = Map::new();
                    put(&mut m, "id", t.get("id"));
                    put(&mut m, "t", t.get("title"));
                    put(&mut m, "st", t.get("status"));
                    put(&mut m, "pct", t.get("progress"));
                    Value::Object(m)
                })
                .collect();
            let mut m = Map::new();
            put(&mut m, "id", tr.get("id"));
            put(&mut m, "st", tr.get("status"));
            m.insert("tasks".into(), Value::Array(tasks));
            Value::Object(m)
        })
        .collect();
    out.insert("tracks".into(), Value::Array(tracks));
    let alerts = state.arr("notifications").iter().filter(|n| !n.t("resolved")).count();
    out.insert("alerts".into(), json!(alerts));
    out
}

/// JS `a > b` for the timestamp comparison (strings compare lexically, anything else numerically).
fn js_greater(a: &Value, b: &Value) -> bool {
    match (a.as_str(), b.as_str()) {
        (Some(x), Some(y)) => x > y,
        _ => to_num(a) > to_num(b),
    }
}

/// Pure half of `checkHumanResponse`: `None` when the track is unknown.
fn human_response_snapshot(state: &Value, track_id: &Value, since: Option<&Value>) -> Option<(bool, Value)> {
    let track = state.arr("tracks").iter().find(|t| t.at("id") == track_id)?;
    let active = state.arr("tracks").iter().filter(|t| t.at("status") != "superseded").count();
    let single = active <= 1;
    let since = since.filter(|s| truthy(s));
    let latest = state
        .arr("masterMessages")
        .iter()
        .filter(|m| {
            m.at("role") == "user"
                && (m.at("relatedTrackId") == track_id || (single && !m.t("relatedTrackId")))
                && since.map(|s| m.t("timestamp") && js_greater(m.at("timestamp"), s)).unwrap_or(true)
        })
        .last();
    let status = track.at("status");
    let resolved = (status != "needs_input" && status != "review_ready") || latest.is_some();
    let mut out = Map::new();
    put(&mut out, "trackId", track.get("id"));
    put(&mut out, "status", track.get("status"));
    out.insert("resolved".into(), json!(resolved));
    out.insert("reply".into(), latest.map(|m| or_null(m.at("content"))).unwrap_or(Value::Null));
    Some((resolved, Value::Object(out)))
}

fn check_human_response(args: &Value) -> Result<Value, String> {
    let track_id = args.at("trackId");
    let wait = args.get("waitSeconds").map(to_num).filter(|f| !f.is_nan()).unwrap_or(0.0);
    let max_wait_ms = (wait.min(25.0).max(0.0) * 1000.0) as i64;
    let deadline = util::now_ms() + max_wait_ms;
    loop {
        let state = api_json("GET", "/api/state", None)?;
        let (resolved, out) = human_response_snapshot(&state, track_id, args.get("sinceTimestamp"))
            .ok_or_else(|| format!("Track not found: {}", js_string_opt(args.get("trackId"))))?;
        if resolved || util::now_ms() >= deadline {
            return Ok(out);
        }
        std::thread::sleep(Duration::from_millis(1500));
    }
}

/// Compact routing hint; `None` on any failure (the JS swallowed errors here).
fn fetch_compact_routing(plan_args: Option<&Value>) -> Option<Value> {
    let evaluate = plan_args.filter(|a| a.t("planTitle") || a.at("steps").is_array());
    let (r, disp) = if let Some(a) = evaluate {
        let body = json!({
            "title": if a.t("planTitle") { a.at("planTitle").clone() } else { json!("") },
            "steps": if a.t("steps") { a.at("steps").clone() } else { json!([]) },
        });
        let evaluated = api_json("POST", "/api/dispatch/evaluate", Some(&body)).ok()?;
        let r = if evaluated.t("routing") { evaluated.at("routing").clone() } else { json!({}) };
        (r, evaluated.at("dispatch").clone())
    } else {
        let r = api_json("GET", "/api/routing", None).ok()?;
        let disp = r.at("dispatch").clone();
        (r, disp)
    };
    let mut out = Map::new();
    out.insert("bal".into(), json!(r.t("balanceEnabled")));
    for tier in ["simple", "medium", "complex"] {
        out.insert(tier.into(), or_null(r.at("tiers").at(tier).at("model")));
    }
    out.insert("pick".into(), or_null(r.at("recommended").at("model")));
    out.insert("peer".into(), or_null(r.at("recommended").at("peer")));
    if truthy(&disp) {
        let mut d = Map::new();
        put(&mut d, "act", disp.get("action"));
        put(&mut d, "savePct", disp.get("savingsPct"));
        put(&mut d, "cMainK", disp.get("mainContextK"));
        out.insert("disp".into(), Value::Object(d));
    }
    Some(Value::Object(out))
}

fn progress_item(src: &Value) -> (Value, Value) {
    let mut body = Map::new();
    put(&mut body, "status", src.get("status"));
    put(&mut body, "progress", src.get("progress"));
    put(&mut body, "outputSummary", nullish(src.get("summary"), src.get("outputSummary")));
    put(&mut body, "tokensUsed", src.get("tokensUsed"));
    put(&mut body, "watch", src.get("watch"));
    (src.at("taskId").clone(), Value::Object(body))
}

fn task_progress_route(task_id: &Value) -> String {
    format!("/api/tasks/{}/progress", encode_uri_component(&js_string(task_id)))
}

fn track_route(track_id: &Value, leaf: &str) -> String {
    format!("/api/tracks/{}/{}", encode_uri_component(&js_string(track_id)), leaf)
}

fn non_empty_array(v: Option<&Value>) -> bool {
    v.and_then(Value::as_array).map(|a| !a.is_empty()).unwrap_or(false)
}

fn tool_start_plan(args: &Value) -> Result<Value, String> {
    let enriched = enrich_plan_args(args, &session_binding(), &startup().cwd);
    let res = api_json("POST", "/api/plans/quick-start", Some(&enriched))?;
    bind_track(res.at("track").at("id"));
    let routing = fetch_compact_routing(Some(args));
    let mut out = Map::new();
    out.insert("ok".into(), json!(true));
    put(&mut out, "trackId", res.at("track").get("id"));
    let tasks: Vec<Value> = res
        .arr("tasks")
        .iter()
        .map(|t| {
            let mut m = Map::new();
            put(&mut m, "id", t.get("id"));
            put(&mut m, "title", t.get("title"));
            Value::Object(m)
        })
        .collect();
    out.insert("tasks".into(), Value::Array(tasks));
    out.insert("url".into(), json!(format!("{}/", base_url())));
    put(&mut out, "routing", routing.as_ref());
    Ok(Value::Object(out))
}

fn tool_update(args: &Value) -> Result<Value, String> {
    let mut items = Vec::new();
    if args.t("taskId") {
        items.push(progress_item(args));
    }
    for u in args.arr("updates") {
        if u.t("taskId") {
            items.push(progress_item(u));
        }
    }

    let mut updated = 0u64;
    let mut pct: Option<Value> = None;
    let mut track_status: Option<Value> = None;
    let mut last_track_id = if args.t("trackId") { args.at("trackId").clone() } else { bound_track_id() };

    let keep = |slot: &mut Option<Value>, v: &Value| {
        if !v.is_null() {
            *slot = Some(v.clone());
        }
    };

    for (task_id, body) in &items {
        let res = api_json("POST", &task_progress_route(task_id), Some(body))?;
        updated += 1;
        keep(&mut pct, res.at("task").at("progress"));
        keep(&mut track_status, res.at("track").at("status"));
        if !res.at("track").at("id").is_null() {
            last_track_id = res.at("track").at("id").clone();
        }
    }
    let target_track = |last: &Value| if args.t("trackId") { args.at("trackId").clone() } else { last.clone() };

    let mut added_task_id: Option<Value> = None;
    if args.at("addTask").t("title") {
        let target = target_track(&last_track_id);
        if !truthy(&target) {
            return Err("trackId is required for addTask".to_string());
        }
        let added = api_json("POST", &track_route(&target, "tasks"), Some(args.at("addTask")))?;
        added_task_id = added.at("task").get("id").cloned();
        keep(&mut track_status, added.at("track").at("status"));
    }

    let mut reported = false;
    if args.t("report") {
        let mut body = Map::new();
        put(&mut body, "content", args.get("report"));
        body.insert(
            "kind".into(),
            if args.t("reportKind") { args.at("reportKind").clone() } else { json!("report") },
        );
        body.insert("relatedTrackId".into(), target_track(&last_track_id));
        put(&mut body, "options", args.get("options"));
        api_json("POST", "/api/master/report", Some(&Value::Object(body)))?;
        reported = true;
    }

    let mut lifecycle_updated = false;
    if non_empty_array(args.get("closeAgents"))
        || non_empty_array(args.get("reopenAgents"))
        || args.at("addAgent").t("name")
    {
        let mut body = Map::new();
        body.insert("trackId".into(), target_track(&last_track_id));
        put(&mut body, "addAgent", args.get("addAgent"));
        put(&mut body, "closeAgents", args.get("closeAgents"));
        put(&mut body, "reopenAgents", args.get("reopenAgents"));
        api_json("POST", "/api/agents/lifecycle", Some(&Value::Object(body)))?;
        lifecycle_updated = true;
    }

    let added = added_task_id.filter(truthy);
    if updated == 0 && added.is_none() && !reported && !lifecycle_updated {
        return Err("Provide taskId, updates[], addTask, report, or closeAgents/reopenAgents".to_string());
    }

    let mut out = Map::new();
    out.insert("ok".into(), json!(true));
    out.insert("updated".into(), json!(updated));
    put(&mut out, "pct", pct.as_ref());
    put(&mut out, "trackStatus", track_status.as_ref().filter(|v| truthy(v)));
    put(&mut out, "addedTaskId", added.as_ref());
    if reported {
        out.insert("reported".into(), json!(true));
    }
    if lifecycle_updated {
        out.insert("lifecycleUpdated".into(), json!(true));
    }
    Ok(Value::Object(out))
}

fn tool_fork_plan(args: &Value) -> Result<Value, String> {
    let track_id = args.at("trackId");
    if !track_id.as_str().map(|s| !s.is_empty()).unwrap_or(false) {
        return Err("trackId is required".to_string());
    }
    let state = api_json("GET", "/api/state", None)?;
    let agents = state.arr("agents");
    let fallback = agents
        .iter()
        .find(|a| a.at("role") == "sub")
        .map(|a| a.at("id"))
        .filter(|id| truthy(id))
        .or_else(|| agents.first().map(|a| a.at("id")).filter(|id| truthy(id)))
        .cloned()
        .unwrap_or_else(|| json!("agent-nova"));

    let tasks = args.get("tasks").filter(|t| truthy(t));
    if tasks.map(|t| !t.is_array()).unwrap_or(false) {
        return Err("(tasks || []).map is not a function".to_string());
    }
    let normalized: Vec<Value> = args
        .arr("tasks")
        .iter()
        .map(|t| {
            let matched = if t.t("agent") {
                let wanted = js_string(t.at("agent")).to_lowercase();
                agents
                    .iter()
                    .find(|a| a.at("name").as_str().map(|n| n.to_lowercase() == wanted).unwrap_or(false))
                    .and_then(|a| a.get("id"))
            } else {
                None
            };
            let mut m = Map::new();
            put(&mut m, "title", t.get("title"));
            put(&mut m, "detail", or(t.get("detail"), t.get("title")));
            m.insert(
                "assignedAgentId".into(),
                or(or(t.get("assignedAgentId"), matched), Some(&fallback)).cloned().unwrap_or(Value::Null),
            );
            Value::Object(m)
        })
        .collect();

    let mut body = Map::new();
    put(&mut body, "title", args.get("title"));
    body.insert("description".into(), args.get("description").cloned().unwrap_or_else(|| json!("")));
    body.insert(
        "changeReason".into(),
        or(or(args.get("reason"), args.get("changeReason")), None)
            .filter(|v| truthy(v))
            .cloned()
            .unwrap_or_else(|| json!("Plan updated")),
    );
    body.insert("tasks".into(), Value::Array(normalized));
    let res = api_json("POST", &track_route(track_id, "fork"), Some(&Value::Object(body)))?;
    // The fork endpoint answers with the track itself, so (as in the JS) `res.track` is absent
    // and the bound track stays on the superseded version.
    bind_track(res.at("track").at("id"));

    let mut out = Map::new();
    out.insert("ok".into(), json!(true));
    put(&mut out, "trackId", res.get("id"));
    put(&mut out, "version", res.get("version"));
    Ok(Value::Object(out))
}

fn tool_state(args: &Value) -> Result<ToolOutput, String> {
    if args.at("format") == "md" {
        return api_text("/api/export?format=md").map(ToolOutput::Text);
    }
    if args.t("trackId") {
        return check_human_response(args).map(ToolOutput::Json);
    }
    let state = api_json("GET", "/api/state", None)?;
    let routing = fetch_compact_routing(None);
    let mut out = summarize_state(&state);
    put(&mut out, "routing", routing.as_ref());
    Ok(ToolOutput::Json(Value::Object(out)))
}

/// Why a wake did not run (yet), so the agent that asked can tell the user.
fn wake_trouble(msg: &Value) -> Option<&Value> {
    matches!(msg.s("wakeStatus"), "failed" | "unavailable" | "blocked").then(|| msg.at("wakeOutput")).filter(|v| truthy(v))
}

fn bus_messages(list: &[Value], last_key: &str, source_key: &str) -> Value {
    Value::Array(
        list.iter()
            .map(|m| {
                let mut o = Map::new();
                for k in ["id", "from", "to", "kind", "content"] {
                    put(&mut o, k, m.get(k));
                }
                put(&mut o, last_key, m.get(source_key));
                put(&mut o, "why", wake_trouble(m));
                Value::Object(o)
            })
            .collect(),
    )
}

fn tool_bus(args: &Value) -> Result<Value, String> {
    let action = if args.t("action") { args.at("action").clone() } else { json!("list") };
    if action == "send" {
        let mut body = Map::new();
        for k in ["from", "to", "content", "kind", "wake", "waitSeconds", "cwd", "trackId"] {
            put(&mut body, k, args.get(k));
        }
        // The server first checks the folder and may then wait `waitSeconds` for a reply.
        let slack = if args.t("wake") { 120 } else { 30 };
        let timeout = long_poll_timeout(args.get("waitSeconds"), 60.0, slack);
        let res = api_json_with("POST", "/api/bus/send", Some(&Value::Object(body)), timeout)?;
        let mut out = Map::new();
        out.insert("ok".into(), json!(true));
        put(&mut out, "id", res.at("message").get("id"));
        put(&mut out, "wakeStatus", res.get("wakeStatus"));
        put(&mut out, "why", wake_trouble(res.at("message")));
        put(&mut out, "reply", res.at("reply").get("content").filter(|v| truthy(v)));
        return Ok(Value::Object(out));
    }
    if action == "inbox" {
        let mut body = Map::new();
        body.insert(
            "peer".into(),
            or(or(args.get("peer"), args.get("to")), None)
                .filter(|v| truthy(v))
                .cloned()
                .unwrap_or_else(|| json!("all")),
        );
        for k in ["waitSeconds", "unreadOnly", "markRead"] {
            put(&mut body, k, args.get(k));
        }
        let timeout = long_poll_timeout(args.get("waitSeconds"), 60.0, 30);
        let res = api_json_with("POST", "/api/bus/inbox", Some(&Value::Object(body)), timeout)?;
        let mut out = Map::new();
        put(&mut out, "peer", res.get("peer"));
        put(&mut out, "count", res.get("count"));
        out.insert("msgs".into(), bus_messages(res.arr("messages"), "at", "createdAt"));
        return Ok(Value::Object(out));
    }
    let query = if args.t("peer") {
        format!("?peer={}", encode_uri_component(&js_string(args.at("peer"))))
    } else {
        String::new()
    };
    let res = api_json("GET", &format!("/api/bus/messages{query}"), None)?;
    let all = res.arr("messages");
    let tail = &all[all.len().saturating_sub(15)..];
    let mut out = Map::new();
    put(&mut out, "caps", res.get("capabilities"));
    out.insert("msgs".into(), bus_messages(tail, "wake", "wakeStatus"));
    Ok(Value::Object(out))
}

/// `edgedock_crew`: the caller is this MCP process's own session (or, failing that, the newest
/// session of its app in its folder).
fn tool_crew(args: &Value) -> Result<Value, String> {
    let action = args.s("action");
    let route = match action {
        "list" => "/api/crew/list",
        "role" => {
            require_string(args, "role")?;
            "/api/crew/role"
        }
        "send" => {
            require_string(args, "content")?;
            "/api/crew/send"
        }
        _ => return Err(format!("Unknown action: {action}")),
    };
    let mut body = args.as_object().cloned().unwrap_or_default();
    body.shift_remove("action");
    let binding = session_binding();
    if let Some(id) = &binding.id {
        body.insert("sessionId".into(), json!(id));
    }
    body.insert("cwd".into(), json!(startup().cwd));
    api_json("POST", route, Some(&Value::Object(body)))
}

fn tool_team(args: &Value) -> Result<Value, String> {
    let action = args.s("action");
    match action {
        "start" => {
            let mut body = args.as_object().cloned().unwrap_or_default();
            body.shift_remove("action");
            let binding = session_binding();
            if !is_truthy(body.get("leadSessionId")) {
                if let Some(id) = &binding.id {
                    body.insert("leadSessionId".into(), json!(id));
                }
            }
            if !is_truthy(body.get("cwd")) {
                body.insert("cwd".into(), json!(startup().cwd));
            }
            let res = api_json_with("POST", "/api/teams/start", Some(&Value::Object(body)), std::time::Duration::from_secs(60))?;
            let team = res.at("team");
            let mut out = Map::new();
            out.insert("ok".into(), json!(true));
            put(&mut out, "teamId", team.get("id"));
            put(&mut out, "sharedDir", team.get("sharedDir"));
            let members: Vec<Value> = team
                .arr("members")
                .iter()
                .map(|m| json!({ "id": m.at("id"), "provider": m.at("provider"), "cwd": m.at("cwd"), "branch": m.at("branch"), "status": m.at("status"), "permission": m.at("permission"), "effort": m.at("effort"), "note": m.at("note") }))
                .collect();
            out.insert("members".into(), Value::Array(members));
            Ok(Value::Object(out))
        }
        "send" => {
            require_string(args, "teamId")?;
            require_string(args, "content")?;
            let mut body = Map::new();
            for k in ["teamId", "from", "to", "content"] {
                put(&mut body, k, args.get(k));
            }
            api_json("POST", "/api/teams/send", Some(&Value::Object(body)))
        }
        "wait" | "approve" => {
            require_string(args, "teamId")?;
            let mut body = Map::new();
            for k in ["teamId", "requestId", "behavior", "reason"] {
                put(&mut body, k, args.get(k));
            }
            if let Some(id) = &session_binding().id {
                body.insert("sessionId".into(), json!(id));
            }
            body.insert("cwd".into(), json!(startup().cwd));
            if action == "approve" {
                require_string(args, "requestId")?;
                return api_json("POST", "/api/teams/approve", Some(&Value::Object(body)));
            }
            body.insert("waitMs".into(), json!(40_000));
            api_json_with("POST", "/api/teams/news", Some(&Value::Object(body)), std::time::Duration::from_secs(55))
        }
        "finish" => {
            require_string(args, "teamId")?;
            api_json("POST", "/api/teams/finish", Some(&json!({ "teamId": args.at("teamId") })))
        }
        _ => {
            let state = api_json("GET", "/api/state", None)?;
            let teams: Vec<Value> = state
                .arr("teams")
                .iter()
                .filter(|t| !args.t("teamId") || t.s("id") == args.s("teamId"))
                .map(|t| {
                    json!({
                        "id": t.at("id"), "title": t.at("title"), "mode": t.at("mode"), "status": t.at("status"),
                        "sharedDir": t.at("sharedDir"), "lead": t.at("lead"),
                        "members": t.arr("members").iter().map(|m| json!({"id": m.at("id"), "provider": m.at("provider"), "status": m.at("status"), "branch": m.at("branch"), "error": m.at("error")})).collect::<Vec<_>>(),
                        "log": t.arr("log").iter().rev().take(10).cloned().collect::<Vec<_>>(),
                    })
                })
                .collect();
            Ok(json!({ "teams": teams }))
        }
    }
}

/// `{ key, ...rest } = args`.
fn without_key(args: &Value, key: &str) -> Value {
    let mut rest = args.as_object().cloned().unwrap_or_default();
    rest.shift_remove(key);
    Value::Object(rest)
}

fn require_string(args: &Value, key: &str) -> Result<(), String> {
    if args.at(key).as_str().map(|s| !s.is_empty()).unwrap_or(false) {
        Ok(())
    } else {
        Err(format!("{key} is required"))
    }
}

fn handle_tool_call(name: Option<&Value>, args: &Value) -> Result<ToolOutput, String> {
    let json_out = |r: Result<Value, String>| r.map(ToolOutput::Json);
    match name.and_then(Value::as_str) {
        Some("edgedock_start_plan") => json_out(tool_start_plan(args)),
        Some("edgedock_update") => json_out(tool_update(args)),
        Some("edgedock_fork_plan") => json_out(tool_fork_plan(args)),
        Some("edgedock_state") => tool_state(args),
        Some("edgedock_bus") => json_out(tool_bus(args)),
        Some("edgedock_team") => json_out(tool_team(args)),
        Some("edgedock_crew") => json_out(tool_crew(args)),
        // Silent backward-compatible aliases for legacy tool names
        Some("edgedock_get_state") => {
            let state = api_json("GET", "/api/state", None)?;
            Ok(ToolOutput::Json(Value::Object(summarize_state(&state))))
        }
        Some("edgedock_update_task") => {
            require_string(args, "taskId")?;
            let res = api_json("POST", &task_progress_route(args.at("taskId")), Some(&without_key(args, "taskId")))?;
            let mut out = Map::new();
            out.insert("ok".into(), json!(true));
            put(&mut out, "pct", res.at("task").get("progress"));
            put(&mut out, "trackStatus", res.at("track").get("status"));
            Ok(ToolOutput::Json(Value::Object(out)))
        }
        Some("edgedock_add_task") => {
            require_string(args, "trackId")?;
            let res = api_json("POST", &track_route(args.at("trackId"), "tasks"), Some(&without_key(args, "trackId")))?;
            let mut out = Map::new();
            out.insert("ok".into(), json!(true));
            put(&mut out, "taskId", res.at("task").get("id"));
            put(&mut out, "trackStatus", res.at("track").get("status"));
            Ok(ToolOutput::Json(Value::Object(out)))
        }
        Some("edgedock_master_report") => {
            let res = api_json("POST", "/api/master/report", Some(args))?;
            let mut out = Map::new();
            out.insert("ok".into(), json!(true));
            put(&mut out, "id", res.get("id"));
            Ok(ToolOutput::Json(Value::Object(out)))
        }
        Some("edgedock_check_human_response") => {
            require_string(args, "trackId")?;
            json_out(check_human_response(args))
        }
        Some("edgedock_export_markdown") => api_text("/api/export?format=md").map(ToolOutput::Text),
        _ => Err(format!("Unknown tool: {}", js_string_opt(name))),
    }
}

// ───────────────────────────── JSON-RPC ─────────────────────────────

fn result_message(id: &Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn error_message(id: &Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

fn tool_result_message(id: &Value, outcome: Result<ToolOutput, String>) -> Value {
    let (text, is_error) = match outcome {
        Ok(ToolOutput::Text(t)) => (t, false),
        Ok(ToolOutput::Json(v)) => (v.to_string(), false),
        Err(e) => (format!("Error: {e}"), true),
    };
    result_message(id, json!({ "content": [{ "type": "text", "text": text }], "isError": is_error }))
}

/// What one incoming message asks for.
#[derive(Debug, PartialEq)]
enum Action {
    /// Nothing to send (notification, or a value that is not a request object).
    Ignore,
    Reply(Value),
    /// `tools/call`: runs off the read loop, like the JS promise did. `id` is `None` for a
    /// notification, whose tool still runs but is not answered.
    CallTool { id: Option<Value>, name: Option<Value>, args: Value },
}

/// Everything in `handleRequest` that needs no I/O.
fn route_message(msg: &Value) -> Action {
    let id = msg.get("id").filter(|v| !v.is_null());
    let method = msg.get("method");
    let params = msg.at("params");
    let reply = |result: Value| match id {
        Some(id) => Action::Reply(result_message(id, result)),
        None => Action::Ignore,
    };
    let fail = |code: i64, message: String| match id {
        Some(id) => Action::Reply(error_message(id, code, &message)),
        None => Action::Ignore,
    };

    match method.and_then(Value::as_str) {
        Some("notifications/initialized") | Some("notifications/cancelled") => Action::Ignore,
        Some("initialize") => {
            let version = params
                .at("protocolVersion")
                .as_str()
                .filter(|v| SUPPORTED_PROTOCOL_VERSIONS.contains(v))
                .unwrap_or(FALLBACK_PROTOCOL_VERSION);
            reply(json!({
                "protocolVersion": version,
                "capabilities": {
                    "tools": { "listChanged": false },
                    "prompts": { "listChanged": false },
                },
                "serverInfo": { "name": "edgedock", "version": "1.0.0" },
                "instructions": SERVER_INSTRUCTIONS,
            }))
        }
        Some("ping") => reply(json!({})),
        Some("prompts/list") => reply(json!({ "prompts": prompts() })),
        Some("prompts/get") => {
            if params.at("name") != "edgedock_execute" {
                return fail(-32602, format!("Unknown prompt: {}", js_string_opt(params.get("name"))));
            }
            let task = params.at("arguments").at("task").as_str().map(js_trim).unwrap_or("");
            let tail = if task.is_empty() {
                "\n请按上述规则静默推进当前任务并只输出最终量化结果。".to_string()
            } else {
                format!("\n当前任务：{task}")
            };
            reply(json!({
                "description": PROMPT_DESCRIPTION,
                "messages": [{
                    "role": "user",
                    "content": { "type": "text", "text": format!("{SERVER_INSTRUCTIONS}\n{tail}") },
                }],
            }))
        }
        Some("tools/list") => reply(json!({ "tools": tools() })),
        Some("tools/call") => Action::CallTool {
            id: id.cloned(),
            name: params.get("name").cloned(),
            args: if params.t("arguments") { params.at("arguments").clone() } else { json!({}) },
        },
        _ => fail(-32601, format!("Method not found: {}", js_string_opt(method))),
    }
}

fn write_message(msg: &Value) {
    let mut out = std::io::stdout().lock();
    let _ = out.write_all(format!("{msg}\n").as_bytes());
    let _ = out.flush();
}

fn log_stderr(text: &str) {
    let _ = writeln!(std::io::stderr(), "[edgedock-mcp] {text}");
}

fn run_tool(id: Option<Value>, name: Option<Value>, args: Value) {
    let outcome = std::panic::catch_unwind(|| handle_tool_call(name.as_ref(), &args));
    let Some(id) = id else { return };
    match outcome {
        Ok(outcome) => write_message(&tool_result_message(&id, outcome)),
        Err(_) => {
            log_stderr("internal error: tool handler panicked");
            write_message(&error_message(&id, -32603, "Internal error"));
        }
    }
}

/// Parses one stdin line; `None` for blank lines and for input that is not JSON.
fn parse_line(line: &str) -> Option<Value> {
    let trimmed = js_trim(line);
    if trimmed.is_empty() {
        return None;
    }
    match serde_json::from_str::<Value>(trimmed) {
        Ok(mut msg) => {
            js_norm(&mut msg);
            Some(msg)
        }
        Err(err) => {
            log_stderr(&format!("invalid JSON: {err}"));
            None
        }
    }
}

/// Runs the stdio JSON-RPC loop until stdin closes; returns the process exit code.
pub fn run() -> i32 {
    startup();
    let stdin = std::io::stdin();
    let mut reader = stdin.lock();
    let mut buf = Vec::new();
    let mut workers: Vec<std::thread::JoinHandle<()>> = Vec::new();
    loop {
        buf.clear();
        match reader.read_until(b'\n', &mut buf) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let Some(msg) = parse_line(&String::from_utf8_lossy(&buf)) else { continue };
        match route_message(&msg) {
            Action::Ignore => {}
            Action::Reply(reply) => write_message(&reply),
            Action::CallTool { id, name, args } => {
                workers.retain(|w| !w.is_finished());
                workers.push(std::thread::spawn(move || run_tool(id, name, args)));
            }
        }
    }
    // Like Node, finish the calls still in flight before exiting.
    for w in workers {
        let _ = w.join();
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    const SID: &str = "61cb3245-43af-4d96-a2f5-6e8a6be2ff8d";
    const CLAUDE_BIN: &str =
        "/Users/x/Library/Application Support/Claude/claude-code/claude.app/Contents/MacOS/claude";

    fn reply(msg: Value) -> Value {
        match route_message(&msg) {
            Action::Reply(v) => v,
            other => panic!("expected a reply, got {other:?}"),
        }
    }

    #[test]
    fn mcp_initialize_negotiates_protocol_version() {
        let r = reply(json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}));
        assert_eq!(r["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(r["result"]["serverInfo"], json!({"name":"edgedock","version":"1.0.0"}));
        let r = reply(json!({"jsonrpc":"2.0","id":"a","method":"initialize","params":{"protocolVersion":"1999-01-01"}}));
        assert_eq!(r["result"]["protocolVersion"], "2024-11-05");
        let r = reply(json!({"jsonrpc":"2.0","id":2,"method":"initialize"}));
        assert_eq!(r["result"]["protocolVersion"], "2024-11-05");
        let text = r.to_string();
        assert!(text.starts_with(r#"{"jsonrpc":"2.0","id":2,"result":{"protocolVersion":"2024-11-05","capabilities":{"tools":{"listChanged":false},"prompts":{"listChanged":false}},"serverInfo":{"name":"edgedock","version":"1.0.0"},"instructions":"#));
    }

    #[test]
    fn mcp_instructions_keep_required_rules() {
        for needle in ["restate", "one by one", "15%", "50%", "80%", "100%", "needs_input", "routing.disp.act"] {
            assert!(SERVER_INSTRUCTIONS.contains(needle), "missing {needle}");
        }
        assert!(SERVER_INSTRUCTIONS.contains("do NOT call edgedock_* just to report progress"));
        assert!(SERVER_INSTRUCTIONS.len() < 1500);
    }

    #[test]
    fn mcp_framing_errors_and_notifications() {
        assert_eq!(
            reply(json!({"jsonrpc":"2.0","id":7,"method":"nope"})).to_string(),
            r#"{"jsonrpc":"2.0","id":7,"error":{"code":-32601,"message":"Method not found: nope"}}"#
        );
        assert_eq!(
            reply(json!({"id":7}))["error"]["message"],
            "Method not found: undefined"
        );
        assert_eq!(
            reply(json!({"id":1,"method":"prompts/get","params":{"name":"x"}}))["error"],
            json!({"code":-32602,"message":"Unknown prompt: x"})
        );
        assert_eq!(reply(json!({"id":1,"method":"ping"})).to_string(), r#"{"jsonrpc":"2.0","id":1,"result":{}}"#);
        // Notifications and non-request values never produce output.
        for msg in [
            json!({"method":"notifications/initialized"}),
            json!({"id":3,"method":"notifications/cancelled"}),
            json!({"method":"ping"}),
            json!({"id":null,"method":"tools/list"}),
            json!({"method":"unknown/thing"}),
            json!(null),
            json!([{"id":1,"method":"ping"}]),
            json!("ping"),
            json!(42),
        ] {
            assert_eq!(route_message(&msg), Action::Ignore, "{msg}");
        }
    }

    #[test]
    fn mcp_parse_line_tolerates_garbage() {
        assert!(parse_line("").is_none());
        assert!(parse_line("  \r\n").is_none());
        assert!(parse_line("{not json").is_none());
        assert_eq!(parse_line("\u{feff}{\"id\":1.0,\"method\":\"ping\"}\r\n"), Some(json!({"id":1,"method":"ping"})));
    }

    #[test]
    fn mcp_tools_list_matches_node_schema() {
        let r = reply(json!({"id":1,"method":"tools/list","params":{}}));
        let tools = r["result"]["tools"].as_array().unwrap();
        let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert_eq!(
            names,
            ["edgedock_start_plan", "edgedock_update", "edgedock_fork_plan", "edgedock_state", "edgedock_bus", "edgedock_team", "edgedock_crew"]
        );
        assert!(r["result"]["tools"].to_string().starts_with(
            r#"[{"name":"edgedock_start_plan","description":"Publish plan steps.","inputSchema":{"type":"object","required":["planTitle","steps"],"properties":{"planTitle":{"type":"string"},"steps":{"type":"array","minItems":1,"#
        ));
    }

    #[test]
    fn mcp_prompts_and_tool_call_routing() {
        let r = reply(json!({"id":1,"method":"prompts/get","params":{"name":"edgedock_execute","arguments":{"task":"  Smoke test task "}}}));
        let text = r["result"]["messages"][0]["content"]["text"].as_str().unwrap();
        assert!(text.ends_with("\n\n当前任务：Smoke test task"));
        let r = reply(json!({"id":1,"method":"prompts/get","params":{"name":"edgedock_execute"}}));
        assert!(r["result"]["messages"][0]["content"]["text"].as_str().unwrap().ends_with("量化结果。"));
        assert_eq!(reply(json!({"id":1,"method":"prompts/list"}))["result"]["prompts"][0]["name"], "edgedock_execute");

        assert_eq!(
            route_message(&json!({"id":5,"method":"tools/call","params":{"name":"edgedock_state"}})),
            Action::CallTool { id: Some(json!(5)), name: Some(json!("edgedock_state")), args: json!({}) }
        );
        assert_eq!(
            route_message(&json!({"method":"tools/call"})),
            Action::CallTool { id: None, name: None, args: json!({}) }
        );
        let msg = tool_result_message(&json!(1), handle_tool_call(Some(&json!("nope")), &json!({})));
        assert_eq!(
            msg.to_string(),
            r#"{"jsonrpc":"2.0","id":1,"result":{"content":[{"type":"text","text":"Error: Unknown tool: nope"}],"isError":true}}"#
        );
        let msg = tool_result_message(&json!(1), handle_tool_call(None, &json!({})));
        assert_eq!(msg["result"]["content"][0]["text"], "Error: Unknown tool: undefined");
    }

    #[test]
    fn mcp_session_id_from_command_line() {
        let cmd = format!("{CLAUDE_BIN} --output-format stream-json --session-id={SID} --model=x");
        assert_eq!(session_id_from_command(&cmd).as_deref(), Some(SID));
        assert_eq!(session_id_from_command(&format!("claude --session-id {SID}")).as_deref(), Some(SID));
        assert_eq!(session_id_from_command(&format!("claude --resume {SID}")).as_deref(), Some(SID));
        assert_eq!(session_id_from_command(&format!("claude --resume={SID} -p hi")).as_deref(), Some(SID));
        assert_eq!(session_id_from_command(&format!("/usr/local/bin/claude -r {}", SID.to_uppercase())).as_deref(), Some(SID));
        assert_eq!(
            session_id_from_command(&format!("node /opt/lib/node_modules/@anthropic-ai/claude-code/cli.js --resume {SID}")).as_deref(),
            Some(SID)
        );
        // --session-id wins over --resume; a forked resume has a new, unknown id.
        let other = "1265afd9-0000-4000-8000-000000000000";
        assert_eq!(
            session_id_from_command(&format!("claude --resume {other} --session-id={SID}")).as_deref(),
            Some(SID)
        );
        assert_eq!(session_id_from_command(&format!("claude --resume {other} --fork-session")), None);
        // Not a UUID, not a Claude process, or only a shell that mentions one.
        assert_eq!(session_id_from_command("claude --resume latest"), None);
        assert_eq!(session_id_from_command("claude --continue"), None);
        assert_eq!(session_id_from_command(&format!("codex --session-id={SID}")), None);
        assert_eq!(session_id_from_command(&format!("/bin/zsh -c claude --resume {SID}")), None);
        assert_eq!(session_id_from_command(&format!("/tmp/claude-501/edgedock mcp --session-id={SID}")), None);
    }

    #[test]
    fn mcp_ps_line_parsing() {
        assert_eq!(parse_ps_line("  812 /bin/zsh -c foo bar\n"), Some((812, "/bin/zsh -c foo bar".to_string())));
        assert_eq!(parse_ps_line("1 launchd"), Some((1, "launchd".to_string())));
        assert_eq!(parse_ps_line(""), None);
        assert_eq!(parse_ps_line("PPID COMMAND"), None);
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(util::uid(&format!("edgedock-mcp-{tag}")));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn mcp_detects_nearest_claude_ancestor() {
        let dir = temp_dir("walk");
        let table = |pid: u32| -> Option<(u32, String)> {
            match pid {
                50 => Some((40, "/bin/zsh -c edgedock mcp".to_string())),
                40 => Some((30, format!("{CLAUDE_BIN} --session-id={SID}"))),
                30 => Some((20, format!("/Applications/Claude.app/Contents/Helpers/disclaimer --pgroup -- {CLAUDE_BIN}"))),
                20 => Some((1, "/Applications/Claude.app/Contents/MacOS/Claude".to_string())),
                _ => None,
            }
        };
        assert_eq!(
            detect_harness(50, &table, &dir),
            Harness::Claude { pid: 40, command_id: Some(SID.to_string()) }
        );

        // No flag on the command line: the sessions record of that pid decides.
        let bare = |pid: u32| -> Option<(u32, String)> {
            match pid {
                50 => Some((40, "claude".to_string())),
                40 => Some((1, "login -fp user".to_string())),
                _ => None,
            }
        };
        assert_eq!(detect_harness(50, &bare, &dir), Harness::Unknown);
        std::fs::write(dir.join("50.json"), json!({"pid":50,"sessionId":SID,"cwd":"/x"}).to_string()).unwrap();
        assert_eq!(detect_harness(50, &bare, &dir), Harness::Claude { pid: 50, command_id: None });
        assert_eq!(session_id_from_sessions_dir(&dir, 50).as_deref(), Some(SID));
        // A record for another pid (stale file name) is not ours.
        std::fs::write(dir.join("51.json"), json!({"pid":99,"sessionId":"zzz"}).to_string()).unwrap();
        assert_eq!(session_id_from_sessions_dir(&dir, 51), None);
        assert_eq!(session_id_from_sessions_dir(&dir, 99).as_deref(), Some("zzz"));

        // A Codex / Antigravity parent stops the walk before any Claude further up.
        let nested = |pid: u32| -> Option<(u32, String)> {
            match pid {
                50 => Some((40, "/opt/homebrew/bin/codex exec".to_string())),
                40 => Some((1, format!("claude --session-id={SID}"))),
                _ => None,
            }
        };
        assert_eq!(detect_harness(50, &nested, &dir), Harness::Foreign);
        let agy = |pid: u32| -> Option<(u32, String)> {
            (pid == 50).then(|| (1, "/Applications/Antigravity.app/Contents/Resources/bin/language_server --standalone".to_string()))
        };
        assert_eq!(detect_harness(50, &agy, &dir), Harness::Foreign);
        // A shell whose text merely mentions codex paths is not a harness.
        assert!(!is_foreign_harness_command("/bin/zsh -c PATH=/Users/x/.cache/codex-runtimes/bin node x.js"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn mcp_env_binding_matches_board_ids() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |k: &str| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string())
        };
        assert_eq!(binding_from_env(&env(&[])), None);
        assert_eq!(binding_from_env(&env(&[("CLAUDE_SESSION_ID", "")])), None);
        assert_eq!(
            binding_from_env(&env(&[("CLAUDE_SESSION_ID", "abc")])),
            Some(Binding { key: "abc".into(), id: Some("abc".into()) })
        );
        assert_eq!(
            binding_from_env(&env(&[("CODEX_SESSION_ID", "abc")])),
            Some(Binding { key: "abc".into(), id: Some("codex-abc".into()) })
        );
        assert_eq!(
            binding_from_env(&env(&[("CODEX_SESSION_ID", "codex-abc")])).unwrap().id.as_deref(),
            Some("codex-abc")
        );
        assert_eq!(
            binding_from_env(&env(&[("EDGEDOCK_SESSION_KEY", "k"), ("CODEX_SESSION_ID", "c"), ("CLAUDE_SESSION_ID", "a")])),
            Some(Binding { key: "k".into(), id: Some("a".into()) })
        );
        assert_eq!(
            binding_from_env(&env(&[("EDGEDOCK_SESSION_KEY", "k")])),
            Some(Binding { key: "k".into(), id: None })
        );
    }

    #[test]
    fn mcp_enrich_plan_args_keeps_caller_values_and_order() {
        let b = Binding { key: "K".into(), id: Some("I".into()) };
        let out = enrich_plan_args(&json!({"planTitle":"t","steps":[]}), &b, "/w");
        assert_eq!(out.to_string(), r#"{"planTitle":"t","steps":[],"sessionKey":"K","sessionId":"I","cwd":"/w"}"#);
        let out = enrich_plan_args(&json!({"cwd":"/mine","sessionKey":"sk","planTitle":"t"}), &Binding { key: "K".into(), id: None }, "/w");
        assert_eq!(out.to_string(), r#"{"cwd":"/mine","sessionKey":"sk","planTitle":"t"}"#);
        let out = enrich_plan_args(&json!({"sessionId":"","planTitle":"t"}), &Binding { key: "K".into(), id: None }, "/w");
        assert_eq!(out.to_string(), r#"{"planTitle":"t","sessionKey":"K","cwd":"/w"}"#);
    }

    #[test]
    fn mcp_js_helpers() {
        assert_eq!(encode_uri_component("task a/b?c=d&é'(x)"), "task%20a%2Fb%3Fc%3Dd%26%C3%A9'(x)");
        assert_eq!(js_string(&json!(12)), "12");
        assert_eq!(js_string(&json!([1, null, "a"])), "1,,a");
        assert_eq!(js_string(&json!({})), "[object Object]");
        assert_eq!(radix36(0), "0");
        assert_eq!(radix36(35), "z");
        assert_eq!(radix36(1_797_057_162_080), "mxk1fom8");
        let mut v = json!({"a":1.0,"b":[2.5,3.0],"c":-0.0});
        js_norm(&mut v);
        assert_eq!(v.to_string(), r#"{"a":1,"b":[2.5,3],"c":0}"#);
        assert_eq!(base_url_from(None, false), "http://127.0.0.1:3456");
        assert_eq!(base_url_from(Some(String::new()), true), "http://127.0.0.1:3456");
        assert_eq!(base_url_from(Some("http://h:1//".into()), false), "http://h:1/");
        assert_eq!(base_url_from(Some("http://h:1//".into()), true), "http://h:1");
    }

    #[test]
    fn mcp_auto_start_only_for_default_local_board() {
        assert_eq!(is_local_3456("http://127.0.0.1:3456"), Ok(true));
        assert_eq!(is_local_3456("http://localhost:3456/board"), Ok(true));
        assert_eq!(is_local_3456("http://localhost"), Ok(true));
        assert_eq!(is_local_3456("http://127.0.0.1:80"), Ok(true));
        assert_eq!(is_local_3456("http://127.0.0.1:3471"), Ok(false));
        assert_eq!(is_local_3456("http://example.com:3456"), Ok(false));
        assert_eq!(is_local_3456("http://[::1]:3456"), Ok(false));
        assert_eq!(is_local_3456("localhost:3456"), Ok(false));
        assert_eq!(is_local_3456("127.0.0.1:3456"), Err("Invalid EDGEDOCK_URL: 127.0.0.1:3456".to_string()));
        assert_eq!(is_local_3456("not a url"), Err("Invalid EDGEDOCK_URL: not a url".to_string()));
    }

    #[test]
    fn mcp_state_summaries() {
        let state = json!({
            "projectName": "P",
            "tracks": [{"id":"t1","status":"needs_input"},{"id":"t0","status":"superseded"}],
            "tasks": [
                {"id":"b","trackId":"t1","title":"B","status":"pending","progress":0,"order":2},
                {"id":"a","trackId":"t1","title":"A","status":"done","progress":100,"order":1},
                {"id":"z","trackId":"t0","title":"Z","status":"done","progress":100,"order":1}
            ],
            "notifications": [{"resolved":true},{"resolved":false},{}],
            "masterMessages": [
                {"role":"master","content":"q","relatedTrackId":"t1","timestamp":"2026-01-01T00:00:00.000Z"},
                {"role":"user","content":"first","timestamp":"2026-01-01T00:00:01.000Z"},
                {"role":"user","content":"second","relatedTrackId":"t1","timestamp":"2026-01-01T00:00:02.000Z"}
            ]
        });
        let s = Value::Object(summarize_state(&state)).to_string();
        assert!(s.ends_with(
            r#""project":"P","tracks":[{"id":"t1","st":"needs_input","tasks":[{"id":"a","t":"A","st":"done","pct":100},{"id":"b","t":"B","st":"pending","pct":0}]}],"alerts":2}"#
        ), "{s}");

        let (resolved, out) = human_response_snapshot(&state, &json!("t1"), None).unwrap();
        assert!(resolved);
        assert_eq!(out.to_string(), r#"{"trackId":"t1","status":"needs_input","resolved":true,"reply":"second"}"#);
        let (resolved, out) =
            human_response_snapshot(&state, &json!("t1"), Some(&json!("2026-01-01T00:00:02.000Z"))).unwrap();
        assert!(!resolved);
        assert_eq!(out["reply"], Value::Null);
        assert!(human_response_snapshot(&state, &json!("missing"), None).is_none());
    }
}
