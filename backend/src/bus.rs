//! Three-client agent bus (port of `server/agent-bus.mjs`).
//!
//! Messages between Claude / Codex / Gemini (and custom peers from `peers.json`) are queued in
//! `state.agentMessages`. A message sent with `wake: true` additionally wakes the target: a CLI
//! peer is spawned with the message as its prompt, an OpenAI/Ollama-compatible peer gets a
//! `/chat/completions` call. The wake runs on its own thread and never holds the store lock
//! while it blocks.

use crate::router::{js_string, js_string_or_empty};
use crate::store::{Shared, Store};
use crate::util::{home_dir, now_iso, take_chars, to_num, truthy, uid, V};
use regex::Regex;
use serde_json::{json, Map, Value};
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

macro_rules! static_re {
    ($pat:expr) => {{
        static R: OnceLock<Regex> = OnceLock::new();
        R.get_or_init(|| Regex::new($pat).expect("valid static regex"))
    }};
}

const ALLOWED_BUS_KINDS: [&str; 5] = ["chat", "handoff", "review", "reply", "wake"];
const MAX_BUS_MESSAGES: usize = 200;
const HTTP_WAKE_TIMEOUT: Duration = Duration::from_secs(60);
/// A review of real work takes minutes.
const CLI_WAKE_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// How long a folder may take to open before we say macOS is asking the user about it.
const FOLDER_CHECK_WAIT: Duration = Duration::from_secs(2);
/// How long a wake waits for the user to answer that.
const FOLDER_ANSWER_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const CLI_MAX_BUFFER: usize = 1024 * 1024;

/// JS `path.resolve(p)`: absolute against the current directory, `.` / `..` folded lexically.
fn resolve_path(p: &Path) -> PathBuf {
    let absolute = if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/")).join(p)
    };
    let mut out = PathBuf::new();
    for part in absolute.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// `EDGEDOCK_PEERS_FILE`, else `<project>/data/peers.json`.
pub fn get_peers_file_path() -> PathBuf {
    match std::env::var_os("EDGEDOCK_PEERS_FILE") {
        Some(p) if !p.is_empty() => resolve_path(Path::new(&p)),
        _ => resolve_path(&crate::util::data_dir().join("peers.json")),
    }
}

fn expand_env_value(raw: &str) -> String {
    static_re!(r"\$\{([A-Z0-9_]+)\}")
        .replace_all(raw, |caps: &regex::Captures| std::env::var(&caps[1]).unwrap_or_default())
        .into_owned()
}

fn has_peer_name(p: &Value) -> bool {
    p.as_object().is_some() && p.at("name").as_str().map(|n| !n.trim().is_empty()).unwrap_or(false)
}

fn peer_type(p: &Value) -> &'static str {
    match p.s("type") {
        "openai" => "openai",
        "cli" => "cli",
        _ => "ollama",
    }
}

fn string_list(v: &Value) -> Value {
    Value::Array(v.as_array().map(|a| a.iter().map(|x| json!(js_string(x))).collect()).unwrap_or_default())
}

fn load_custom_peers_from(peers_path: &Path) -> Vec<Value> {
    let Ok(raw) = std::fs::read_to_string(peers_path) else { return Vec::new() };
    let Ok(parsed) = serde_json::from_str::<Value>(&raw) else { return Vec::new() };
    let list: &[Value] = match &parsed {
        Value::Array(items) => items,
        other => other.arr("peers"),
    };
    list.iter()
        .filter(|p| has_peer_name(p))
        .map(|p| {
            // Keys the JS leaves `undefined` are left out.
            let mut peer = Map::new();
            peer.insert("name".into(), json!(normalize_peer(p.s("name"))));
            peer.insert("type".into(), json!(peer_type(p)));
            if let Some(command) = p.at("command").as_str() {
                peer.insert("command".into(), json!(command.trim()));
            }
            if p.at("args").is_array() {
                peer.insert("args".into(), string_list(p.at("args")));
            }
            match p.at("baseUrl").as_str().map(str::trim).filter(|u| !u.is_empty()) {
                Some(url) => {
                    peer.insert("baseUrl".into(), json!(url));
                }
                None if p.s("type") == "ollama" => {
                    peer.insert("baseUrl".into(), json!("http://127.0.0.1:11434/v1"));
                }
                None => {}
            }
            if let Some(model) = p.at("model").as_str() {
                peer.insert("model".into(), json!(model.trim()));
            }
            if let Some(key) = p.at("apiKey").as_str() {
                peer.insert("apiKey".into(), json!(key.trim()));
            }
            Value::Object(peer)
        })
        .collect()
}

pub fn load_custom_peers() -> Vec<Value> {
    load_custom_peers_from(&get_peers_file_path())
}

fn save_custom_peers_to(target: &Path, peers: &Value) -> Result<(), String> {
    let Some(list) = peers.as_array() else {
        return Err(crate::util::tr("peers 必须为数组", "peers must be an array").to_string());
    };
    let normalized: Vec<Value> = list
        .iter()
        .filter(|p| has_peer_name(p))
        .map(|p| {
            let mut peer = Map::new();
            peer.insert("name".into(), json!(normalize_peer(p.s("name"))));
            peer.insert("type".into(), json!(peer_type(p)));
            if p.t("command") {
                peer.insert("command".into(), json!(js_string(p.at("command")).trim()));
            }
            if p.at("args").is_array() {
                peer.insert("args".into(), string_list(p.at("args")));
            }
            for key in ["baseUrl", "model", "apiKey"] {
                if p.t(key) {
                    peer.insert(key.into(), json!(js_string(p.at(key)).trim()));
                }
            }
            Value::Object(peer)
        })
        .collect();

    if let Some(dir) = target.parent() {
        std::fs::create_dir_all(dir).map_err(|e| crate::trf!("无法创建目录 {}: {e}", "Couldn't create folder {}: {e}", dir.display()))?;
    }
    let tmp = PathBuf::from(format!("{}.{}.tmp", target.display(), std::process::id()));
    let body = serde_json::to_string_pretty(&json!({ "peers": normalized }))
        .map_err(|e| crate::trf!("无法序列化 peers: {e}", "Couldn't serialize peers: {e}"))?;
    std::fs::write(&tmp, format!("{body}\n")).map_err(|e| crate::trf!("无法写入 {}: {e}", "Couldn't write {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, target).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        crate::trf!("无法写入 {}: {e}", "Couldn't write {}: {e}", target.display())
    })
}

/// `peers` is the JS array (anything else is an error or treated as empty, as in JS).
pub fn save_custom_peers(peers: &Value) -> Result<(), String> {
    save_custom_peers_to(&get_peers_file_path(), peers)
}

pub fn normalize_peer(name: &str) -> String {
    let clean = name.trim().trim_start_matches('@').to_lowercase();
    if clean.is_empty() {
        return String::new();
    }
    if static_re!(r"^(claude|fable|sonnet|opus)").is_match(&clean) {
        return "claude".to_string();
    }
    if static_re!(r"^(codex|gpt|openai)").is_match(&clean) {
        return "codex".to_string();
    }
    if static_re!(r"^(gemini|antigravity|agy)").is_match(&clean) {
        return "gemini".to_string();
    }
    if static_re!(r"^(all|\*|broadcast)$").is_match(&clean) {
        return "all".to_string();
    }
    if static_re!(r"^(human|user|我)$").is_match(&clean) {
        return "human".to_string();
    }
    clean
}

fn is_executable_file(path: &str) -> bool {
    std::fs::metadata(path).map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0).unwrap_or(false)
}

/// JS `path.join(dir, name)` for the simple case used here: plain concatenation, so an
/// absolute `name` does *not* replace `dir` (as in Node).
fn join_dir(dir: &str, name: &str) -> String {
    format!("{}/{}", dir.trim_end_matches('/'), name)
}

pub(crate) fn find_executable(candidates: &[&str], extra_paths: &[&str]) -> Option<String> {
    let path_var = std::env::var("PATH").unwrap_or_default();
    let mut path_dirs: Vec<String> =
        path_var.split(':').filter(|d| !d.is_empty()).map(str::to_string).collect();
    let local_bin = home_dir().join(".local").join("bin").to_string_lossy().into_owned();
    if !path_dirs.contains(&local_bin) {
        path_dirs.insert(0, local_bin);
    }
    for name in candidates {
        for dir in &path_dirs {
            let full = join_dir(dir, name);
            if is_executable_file(&full) {
                return Some(full);
            }
        }
    }
    extra_paths.iter().find(|p| is_executable_file(p)).map(|p| p.to_string())
}

fn capabilities_with(custom_peers: &[Value]) -> Value {
    let claude_bin = find_executable(&["claude"], &[]);
    let gemini_bin = find_executable(&["agy", "gemini"], &[]);
    let codex_bin = find_executable(
        &["codex"],
        &[
            "/Applications/ChatGPT.app/Contents/Resources/codex-cli/CodexCLI.app/Contents/MacOS/codex",
            "/Applications/Codex.app/Contents/Resources/codex",
        ],
    );
    let builtin = |bin: &Option<String>| {
        json!({
            "installed": bin.is_some(),
            "bin": bin,
            "mode": if bin.is_some() { "bus+wake" } else { "bus-only" },
        })
    };
    let mut caps = Map::new();
    caps.insert("claude".into(), builtin(&claude_bin));
    caps.insert("gemini".into(), builtin(&gemini_bin));
    caps.insert("codex".into(), builtin(&codex_bin));

    for peer in custom_peers {
        let name = peer.s("name").to_string();
        match peer.s("type") {
            "openai" | "ollama" => {
                let base_url = peer.opt_s("baseUrl");
                let mut cap = Map::new();
                cap.insert("installed".into(), json!(base_url.is_some()));
                cap.insert("bin".into(), json!(base_url));
                cap.insert("mode".into(), json!(if base_url.is_some() { "bus+wake" } else { "bus-only" }));
                cap.insert("type".into(), peer.at("type").clone());
                if let Some(model) = peer.get("model") {
                    cap.insert("model".into(), model.clone());
                }
                caps.insert(name, Value::Object(cap));
            }
            "cli" => {
                let resolved = peer.opt_s("command").and_then(|c| find_executable(&[c], &[]));
                caps.insert(
                    name,
                    json!({
                        "installed": resolved.is_some(),
                        "bin": resolved,
                        "mode": if resolved.is_some() { "bus+wake" } else { "bus-only" },
                        "type": "cli",
                    }),
                );
            }
            _ => {}
        }
    }
    Value::Object(caps)
}

pub fn get_bus_capabilities() -> Value {
    capabilities_with(&load_custom_peers())
}

fn build_wake_args(peer: &str, prompt: &str, session: Option<&str>, cwd: &Path) -> Vec<String> {
    if peer == "codex" {
        // A folder that only holds repositories is not one itself, and Codex would refuse to start
        // there. What it may touch stays as the user set it.
        let mut args = vec!["exec".to_string(), "--skip-git-repo-check".to_string()];
        args.extend(crate::agent_launch::codex_args());
        args.push(prompt.to_string());
        return args;
    }
    // claude, agy, gemini all support -p <prompt>
    let mut args = if peer == "claude" {
        let mut args = crate::agent_launch::claude_args(&cwd.to_string_lossy(), "");
        args.extend(["-p".to_string(), prompt.to_string()]);
        args
    } else {
        vec!["-p".to_string(), format!("{prompt}\n\n{}", crate::agent_launch::scope_rule())]
    };
    if let Some(id) = session {
        args.extend(["--session-id".to_string(), id.to_string()]);
    }
    args
}

fn random_uuid() -> Option<String> {
    let mut b = [0u8; 16];
    std::fs::File::open("/dev/urandom").ok()?.read_exact(&mut b).ok()?;
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let hex: String = b.iter().map(|x| format!("{x:02x}")).collect();
    Some(format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..]))
}

fn lock(shared: &Shared) -> MutexGuard<'_, Store> {
    shared.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn push_bus_message(store: &mut Store, msg: Value) {
    let messages = store.state.arr_mut("agentMessages");
    messages.push(msg);
    let len = messages.len();
    if len > MAX_BUS_MESSAGES {
        messages.drain(..len - MAX_BUS_MESSAGES);
    }
}

/// Mirrors a JS mutation of the queued `msg` object (a no-op once it has been trimmed away).
fn patch_wake(store: &mut Store, id: &str, status: &str, output: &str) {
    if let Some(m) = store.state.arr_mut("agentMessages").iter_mut().rev().find(|m| m.s("id") == id) {
        m.set("wakeStatus", status);
        m.set("wakeOutput", output);
    }
}

/// What the environment contributes to a send (read once per call, as the JS does).
struct BusEnv {
    peers_file: PathBuf,
    disable_cli_wake: bool,
}

impl BusEnv {
    fn from_process() -> BusEnv {
        BusEnv {
            peers_file: get_peers_file_path(),
            disable_cli_wake: std::env::var("EDGEDOCK_DISABLE_WAKE").map(|v| v == "1").unwrap_or(false),
        }
    }
}

enum WakeJob {
    Http { endpoint: String, api_key: String, model: String, prompt: String },
    /// `session`: the id the peer's session was told to use, when it takes one.
    Cli { bin: String, args: Vec<String>, cwd: PathBuf, session: Option<String> },
}

struct WakeOutcome {
    status: &'static str,
    output: String,
    reply: Option<Value>,
}

fn call_http_peer(endpoint: &str, api_key: &str, model: &str, prompt: &str) -> Result<String, String> {
    let agent = ureq::AgentBuilder::new().timeout(HTTP_WAKE_TIMEOUT).build();
    let mut request = agent.post(endpoint).set("Content-Type", "application/json");
    if !api_key.is_empty() {
        request = request.set("Authorization", &format!("Bearer {api_key}"));
    }
    let body = json!({
        "model": model,
        "temperature": 0.3,
        "messages": [{ "role": "user", "content": prompt }],
    });
    let response = match request.send_string(&body.to_string()) {
        Ok(response) => response,
        Err(ureq::Error::Status(code, _)) => return Err(format!("HTTP {code}")),
        Err(other) => return Err(other.to_string()),
    };
    if !(200..300).contains(&response.status()) {
        return Err(format!("HTTP {}", response.status()));
    }
    let text = response.into_string().map_err(|e| e.to_string())?;
    let data: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    let content = data.at("choices").get(0).map(|c| c.at("message").at("content")).unwrap_or(&Value::Null);
    Ok(js_string_or_empty(content).trim().to_string())
}

/// Reads a pipe to its end (keeping at most `CLI_MAX_BUFFER` bytes) and hands the bytes back.
fn drain_pipe<R: Read + Send + 'static>(mut pipe: R, overflow: Arc<AtomicBool>) -> mpsc::Receiver<Vec<u8>> {
    let (tx, rx) = mpsc::channel();
    let reader = std::thread::Builder::new().name("bus-wake-pipe".into()).spawn(move || {
        let mut collected: Vec<u8> = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            match pipe.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if collected.len() + n > CLI_MAX_BUFFER {
                        overflow.store(true, Ordering::SeqCst);
                    } else {
                        collected.extend_from_slice(&chunk[..n]);
                    }
                }
            }
        }
        let _ = tx.send(collected);
    });
    drop(reader);
    rx
}

/// Opens `cwd` on its own thread. In Documents, Desktop or Downloads macOS may first ask the user,
/// and the read hangs until they answer; a CLI started there would hang the same way, silently.
/// Sends false when access was refused.
fn check_folder(cwd: &Path) -> mpsc::Receiver<bool> {
    let (tx, rx) = mpsc::channel();
    let cwd = cwd.to_path_buf();
    let _ = std::thread::Builder::new().name("bus-folder".into()).spawn(move || {
        let refused = std::fs::read_dir(&cwd).err().is_some_and(|e| e.kind() == std::io::ErrorKind::PermissionDenied);
        let _ = tx.send(!refused);
    });
    rx
}

fn folder_refused(cwd: &Path) -> String {
    crate::trf!(
        "macOS 没有允许 EdgeDock 打开 {}。请在 系统设置 › 隐私与安全性 › 文件与文件夹 里允许 EdgeDock，再叫一次",
        "macOS doesn't let EdgeDock open {}. Allow EdgeDock in System Settings › Privacy & Security › Files & Folders, then try again",
        cwd.display()
    )
}

/// JS `execFile(bin, args, { cwd, timeout, maxBuffer: 1 MiB })`: `Ok(trimmed stdout)` or
/// `Err(stderr || error message)`.
///
/// `waiting` says whether the peer is waiting for the user: that time does not count.
fn run_cli_peer(bin: &str, args: &[String], cwd: &Path, timeout: Duration, waiting: &dyn Fn() -> bool) -> Result<String, String> {
    let mut command = crate::agent_launch::command(bin);
    // A board started from inside a Claude session carries that session's settings; the peer
    // is not that session.
    if std::env::var_os("CLAUDECODE").is_some() {
        for (key, _) in std::env::vars_os().filter(|(k, _)| k.to_string_lossy().starts_with("CLAUDE")) {
            command.env_remove(key);
        }
    }
    let mut child = command
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("spawn {bin} {e}"))?;

    let overflow = Arc::new(AtomicBool::new(false));
    let stdout_rx = child.stdout.take().map(|p| drain_pipe(p, overflow.clone()));
    let stderr_rx = child.stderr.take().map(|p| drain_pipe(p, overflow.clone()));

    let started = Instant::now();
    let mut waited = Duration::ZERO;
    let mut looked = Instant::now();
    let mut killed = false;
    let exit = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {}
            Err(_) => break None,
        }
        let since = looked.elapsed();
        if since >= Duration::from_millis(500) || started.elapsed().saturating_sub(waited) >= timeout {
            looked = Instant::now();
            if waiting() {
                waited += since;
            }
        }
        if started.elapsed().saturating_sub(waited) >= timeout || overflow.load(Ordering::SeqCst) {
            let _ = child.kill();
            killed = true;
            break child.wait().ok();
        }
        std::thread::sleep(Duration::from_millis(40));
    };

    // A grandchild may keep the pipes open after the child is gone: don't wait for it forever.
    let grace = if killed { Duration::from_secs(1) } else { Duration::from_secs(5) };
    let collect = |rx: Option<mpsc::Receiver<Vec<u8>>>| -> String {
        rx.and_then(|rx| rx.recv_timeout(grace).ok())
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
            .unwrap_or_default()
    };
    let stdout = collect(stdout_rx);
    let stderr = collect(stderr_rx);

    let succeeded = !killed && !overflow.load(Ordering::SeqCst) && exit.map(|s| s.success()).unwrap_or(false);
    if succeeded {
        return Ok(stdout.trim().to_string());
    }
    if overflow.load(Ordering::SeqCst) {
        return Err("stdout maxBuffer length exceeded".to_string());
    }
    // What a stopped CLI had printed so far is its progress, not the reason.
    if killed {
        let secs = timeout.as_secs();
        return Err(crate::trf!("超过 {secs} 秒没有完成，已停止", "Stopped: not finished after {secs} seconds") + crate::agent_launch::folder_hint(cwd));
    }
    if !stderr.is_empty() {
        return Err(stderr);
    }
    Err(format!("Command failed: {} {}", bin, args.join(" ")))
}

/// Runs the wake (blocking, store unlocked), then records the result under the lock.
#[allow(clippy::too_many_arguments)]
fn perform_wake(shared: &Shared, job: WakeJob, folder: Option<mpsc::Receiver<bool>>, msg_id: &str, from: &str, to: &str, track_id: Option<&str>) -> WakeOutcome {
    let result = match &job {
        WakeJob::Http { endpoint, api_key, model, prompt } => call_http_peer(endpoint, api_key, model, prompt),
        WakeJob::Cli { bin, args, cwd, session } => match folder.map(|rx| rx.recv_timeout(FOLDER_ANSWER_TIMEOUT)) {
            Some(Ok(false)) => Err(folder_refused(cwd)),
            Some(Err(mpsc::RecvTimeoutError::Timeout)) => Err(crate::util::tr(
                "macOS 的权限弹窗一直没人点，没有叫起来。点「允许」后再叫一次",
                "Nobody answered the macOS permission prompt, so nothing was started. Click Allow, then try again",
            )
            .to_string()),
            _ => {
                let waiting = || session.as_deref().is_some_and(|sid| crate::permissions::session_waits(&lock(shared).state, sid));
                run_cli_peer(bin, args, cwd, CLI_WAKE_TIMEOUT, &waiting)
            }
        },
    };

    let mut store = lock(shared);
    match result {
        Ok(out) => {
            let output = take_chars(&out, 600);
            patch_wake(&mut store, msg_id, "completed", &output);
            let mut reply = None;
            if !out.is_empty() {
                let mut reply_msg = Map::new();
                reply_msg.insert("id".into(), json!(uid("bus")));
                reply_msg.insert("from".into(), json!(to));
                reply_msg.insert("to".into(), json!(from));
                reply_msg.insert("content".into(), json!(take_chars(&out, 4000)));
                reply_msg.insert("kind".into(), json!("reply"));
                reply_msg.insert("replyToId".into(), json!(msg_id));
                if let Some(track_id) = track_id {
                    reply_msg.insert("trackId".into(), json!(track_id));
                }
                reply_msg.insert("readBy".into(), json!([to]));
                reply_msg.insert("wakeStatus".into(), json!("none"));
                reply_msg.insert("createdAt".into(), json!(now_iso()));
                let reply_msg = Value::Object(reply_msg);
                push_bus_message(&mut store, reply_msg.clone());
                reply = Some(reply_msg);
            }
            store.broadcast_state();
            WakeOutcome { status: "completed", output, reply }
        }
        Err(err) => {
            let output = take_chars(err.trim(), 300);
            patch_wake(&mut store, msg_id, "failed", &output);
            store.broadcast_state();
            WakeOutcome { status: "failed", output, reply: None }
        }
    }
}

fn send_result(msg: &Value, reply: Option<Value>) -> Value {
    let mut out = Map::new();
    out.insert("ok".into(), json!(true));
    out.insert("message".into(), msg.clone());
    out.insert("wakeStatus".into(), msg.at("wakeStatus").clone());
    if let Some(reply) = reply {
        out.insert("reply".into(), reply);
    }
    Value::Object(out)
}

fn send_with_env(shared: &Shared, payload: &Value, env: &BusEnv) -> Result<Value, String> {
    if !payload.is_object() {
        return Err(crate::util::tr("Bus 消息载荷必须为 JSON 对象", "Bus message payload must be a JSON object").to_string());
    }
    let from = normalize_peer(&js_string_or_empty(payload.at("from")));
    let to = normalize_peer(&js_string_or_empty(payload.at("to")));
    let content = payload.at("content").as_str().map(str::trim).unwrap_or("").to_string();

    if from.is_empty() {
        return Err(crate::util::tr("from 不能为空", "from can't be empty").to_string());
    }
    if to.is_empty() {
        return Err(crate::util::tr("to 不能为空", "to can't be empty").to_string());
    }
    if content.is_empty() {
        return Err(crate::util::tr("content 不能为空", "content can't be empty").to_string());
    }
    if content.encode_utf16().count() > 8000 {
        return Err(crate::util::tr("content 不能超过 8000 字符", "content can't exceed 8000 characters").to_string());
    }

    let kind = payload.at("kind").as_str().filter(|k| ALLOWED_BUS_KINDS.contains(k)).unwrap_or("chat").to_string();
    let want_wake = payload.t("wake");
    let track_id: Option<String> = payload.at("trackId").as_str().map(str::to_string);
    let cwd: Option<String> =
        payload.at("cwd").as_str().map(str::trim).filter(|c| !c.is_empty()).map(str::to_string);

    let mut msg = Map::new();
    msg.insert("id".into(), json!(uid("bus")));
    msg.insert("from".into(), json!(from));
    msg.insert("to".into(), json!(to));
    msg.insert("content".into(), json!(content));
    msg.insert("kind".into(), json!(kind));
    if let Some(reply_to) = payload.at("replyToId").as_str() {
        msg.insert("replyToId".into(), json!(reply_to));
    }
    if let Some(track_id) = &track_id {
        msg.insert("trackId".into(), json!(track_id));
    }
    if let Some(cwd) = &cwd {
        msg.insert("cwd".into(), json!(cwd));
    }
    msg.insert("readBy".into(), json!([from]));
    msg.insert("wakeStatus".into(), json!(if want_wake { "dispatched" } else { "none" }));
    msg.insert("createdAt".into(), json!(now_iso()));
    let mut msg = Value::Object(msg);
    let msg_id = msg.s("id").to_string();

    {
        let mut store = lock(shared);
        push_bus_message(&mut store, msg.clone());

        if (kind == "handoff" || kind == "review") && payload.at("pushToast") != &Value::Bool(false) {
            let notif_track = track_id
                .clone()
                .filter(|t| !t.is_empty())
                .or_else(|| store.state.arr("tracks").first().and_then(|t| t.opt_s("id")).map(str::to_string))
                .unwrap_or_else(|| "bus".to_string());
            let notif_agent = store
                .state
                .arr("agents")
                .first()
                .and_then(|a| a.opt_s("id"))
                .unwrap_or("agent-master")
                .to_string();
            store.push_notification(json!({
                "trackId": notif_track,
                "agentId": notif_agent,
                "kind": if kind == "review" { "review_ready" } else { "needs_input" },
                "title": format!("{from} → {to} ({kind})"),
                "message": take_chars(&content, 100),
            }));
        }
        store.broadcast_state();
    }

    if !want_wake {
        return Ok(send_result(&msg, None));
    }

    // Marks the wake as not possible on the local copy and on the queued message.
    let unavailable = |msg: &mut Value, output: String| -> Value {
        msg.set("wakeStatus", "unavailable");
        msg.set("wakeOutput", output.clone());
        let mut store = lock(shared);
        patch_wake(&mut store, &msg_id, "unavailable", &output);
        store.broadcast_state();
        drop(store);
        send_result(msg, None)
    };

    if to == "all" || to == "human" {
        return Ok(unavailable(&mut msg, crate::trf!("目标 {to} 不支持 CLI 唤醒，消息已入队", "{to} can't be woken by CLI; message queued")));
    }

    let custom_peers = load_custom_peers_from(&env.peers_file);
    let caps = capabilities_with(&custom_peers);
    let cap = caps.at(&to);
    let custom_peer = custom_peers.iter().find(|p| p.s("name") == to);
    let custom_type = custom_peer.map(|p| p.s("type")).unwrap_or("");

    if !cap.t("installed") || (env.disable_cli_wake && (custom_peer.is_none() || custom_type == "cli")) {
        return Ok(unavailable(
            &mut msg,
            crate::trf!("{to} 未检测到独立 CLI，消息已入队，请在对应会话读取收件箱", "No CLI found for {to}; message queued, read the inbox in that session"),
        ));
    }

    let safe_cwd = cwd
        .as_deref()
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/")));
    let prompt = format!(
        "[EdgeDock Bus from @{from} · kind={kind}] 请直接针对以下协作消息给出精简结论（只输出关键结果，不要过程废话）：\n\n{content}"
    );

    let job = match custom_peer {
        Some(peer) if custom_type == "openai" || custom_type == "ollama" => WakeJob::Http {
            endpoint: format!("{}/chat/completions", peer.s("baseUrl").trim_end_matches('/')),
            api_key: expand_env_value(peer.s("apiKey")),
            model: peer.opt_s("model").unwrap_or("local-model").to_string(),
            prompt,
        },
        _ => {
            let session = (custom_peer.is_none() && to == "claude").then(random_uuid).flatten();
            let args = match custom_peer {
                Some(peer) if custom_type == "cli" => {
                    let template: Vec<&str> = peer.arr("args").iter().filter_map(Value::as_str).collect();
                    let has_placeholder = template.iter().any(|a| a.contains("{{prompt}}"));
                    let mut mapped: Vec<String> =
                        template.iter().map(|a| a.replace("{{prompt}}", &prompt)).collect();
                    if !has_placeholder {
                        mapped.push(prompt.clone());
                    }
                    mapped
                }
                _ => build_wake_args(&to, &prompt, session.as_deref(), &safe_cwd),
            };
            WakeJob::Cli { bin: cap.s("bin").to_string(), args, cwd: safe_cwd, session }
        }
    };

    let mut folder = None;
    if let WakeJob::Cli { cwd, .. } = &job {
        let rx = check_folder(cwd);
        match rx.recv_timeout(FOLDER_CHECK_WAIT) {
            Ok(true) | Err(mpsc::RecvTimeoutError::Disconnected) => {}
            Ok(false) => {
                let output = folder_refused(cwd);
                msg.set("wakeStatus", "failed");
                msg.set("wakeOutput", output.clone());
                let mut store = lock(shared);
                patch_wake(&mut store, &msg_id, "failed", &output);
                store.broadcast_state();
                drop(store);
                return Ok(send_result(&msg, None));
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                let output = crate::trf!(
                    "macOS 正在问能不能让 EdgeDock 打开 {}。请用户在弹窗里点「允许」，点完会自动继续",
                    "macOS is asking whether EdgeDock may open {}. The user needs to click Allow; this continues by itself after that",
                    cwd.display()
                );
                msg.set("wakeStatus", "blocked");
                msg.set("wakeOutput", output.clone());
                let mut store = lock(shared);
                patch_wake(&mut store, &msg_id, "blocked", &output);
                store.broadcast_state();
                drop(store);
                folder = Some(rx);
            }
        }
    }
    let blocked = folder.is_some();

    // The wake runs on its own thread; like the JS promise it keeps going (and records its
    // result in the store) after this call has returned.
    let (tx, rx) = mpsc::channel::<WakeOutcome>();
    let worker = {
        let shared = shared.clone();
        let (msg_id, from, to, track_id) = (msg_id.clone(), from.clone(), to.clone(), track_id.clone());
        std::thread::Builder::new().name("bus-wake".into()).spawn(move || {
            let outcome = perform_wake(&shared, job, folder, &msg_id, &from, &to, track_id.as_deref());
            let _ = tx.send(outcome);
        })
    };
    if let Err(err) = worker {
        let output = take_chars(err.to_string().trim(), 300);
        msg.set("wakeStatus", "failed");
        msg.set("wakeOutput", output.clone());
        let mut store = lock(shared);
        patch_wake(&mut store, &msg_id, "failed", &output);
        store.broadcast_state();
        drop(store);
        return Ok(send_result(&msg, None));
    }

    let wait_raw = to_num(payload.at("waitSeconds"));
    let wait_seconds = if wait_raw.is_nan() { 0.0 } else { wait_raw }.clamp(0.0, 60.0);
    // Whoever asked has to hear about the prompt now, not after waiting for an answer.
    if wait_seconds > 0.0 && !blocked {
        if let Ok(outcome) = rx.recv_timeout(Duration::from_secs_f64(wait_seconds)) {
            msg.set("wakeStatus", outcome.status);
            msg.set("wakeOutput", outcome.output);
            return Ok(send_result(&msg, outcome.reply));
        }
    }
    Ok(send_result(&msg, None))
}

/// Async in JS (may wake a peer CLI / call a custom HTTP peer). Must not hold the store lock
/// while blocking.
///
/// `payload`: `{ from, to, content, kind, wake, waitSeconds, replyToId, trackId, cwd, pushToast }`.
pub fn send_bus_message(shared: &Shared, payload: &Value) -> Result<Value, String> {
    send_with_env(shared, payload, &BusEnv::from_process())
}

/// A JS destructuring default of `true`: only an absent key takes the default.
fn flag_default_true(opts: &Value, key: &str) -> bool {
    match opts.get(key) {
        None => true,
        Some(v) => truthy(v),
    }
}

/// JS `Math.max(1, Math.min(max, Number(limit) || default))`, as a slice length.
fn clamp_limit(opts: &Value, default: f64, max: f64) -> usize {
    let raw = match opts.get("limit") {
        None => default,
        Some(v) => to_num(v),
    };
    let n = if raw.is_nan() || raw == 0.0 { default } else { raw };
    n.min(max).max(1.0) as usize
}

/// `opts`: `{ peer, unreadOnly = true, markRead = true, limit = 20, sinceId }`.
pub fn read_bus_inbox(store: &mut Store, opts: &Value) -> Value {
    let peer_raw = js_string_or_empty(opts.at("peer"));
    let mut p = normalize_peer(if peer_raw.is_empty() { "all" } else { &peer_raw });
    if p.is_empty() {
        p = "all".to_string();
    }
    let unread_only = flag_default_true(opts, "unreadOnly");
    let mark_read = flag_default_true(opts, "markRead");
    let since_id = opts.at("sinceId");
    let max_items = clamp_limit(opts, 20.0, 100.0);

    let all = store.state.arr("agentMessages");
    let mut start = 0;
    if truthy(since_id) {
        if let Some(idx) = all.iter().position(|m| m.at("id") == since_id) {
            start = idx + 1;
        }
    }

    let filtered: Vec<usize> = (start..all.len())
        .filter(|&i| {
            let m = &all[i];
            if p != "all" {
                let addressed = m.s("to") == p || m.s("to") == "all";
                if !addressed || m.s("from") == p {
                    return false;
                }
                if unread_only && m.arr("readBy").iter().any(|r| r.as_str() == Some(p.as_str())) {
                    return false;
                }
            }
            true
        })
        .collect();
    let matched: Vec<usize> = filtered[filtered.len().saturating_sub(max_items)..].to_vec();

    if mark_read && p != "all" && !matched.is_empty() {
        let messages = store.state.arr_mut("agentMessages");
        for &i in &matched {
            let read_by = messages[i].arr_mut("readBy");
            if !read_by.iter().any(|r| r.as_str() == Some(p.as_str())) {
                read_by.push(json!(p));
            }
        }
        store.broadcast_state();
    }

    let all = store.state.arr("agentMessages");
    let messages: Vec<Value> = matched.iter().map(|&i| all[i].clone()).collect();
    json!({
        "peer": p,
        "count": messages.len(),
        "messages": messages,
    })
}

/// `opts`: `{ peer, limit = 40 }`.
pub fn list_bus_messages(store: &Store, opts: &Value) -> Value {
    let all = store.state.arr("agentMessages");
    let p = if opts.t("peer") { normalize_peer(&js_string(opts.at("peer"))) } else { String::new() };
    let filtered: Vec<&Value> = if !p.is_empty() && p != "all" {
        all.iter().filter(|m| m.s("from") == p || m.s("to") == p || m.s("to") == "all").collect()
    } else {
        all.iter().collect()
    };
    let max_items = clamp_limit(opts, 40.0, 200.0);
    let tail = &filtered[filtered.len().saturating_sub(max_items)..];

    json!({
        "capabilities": get_bus_capabilities(),
        "messages": tail,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::create_seed_state;
    use std::io::Write;

    fn shared() -> Shared {
        Store::in_memory(create_seed_state()).into_shared()
    }

    fn temp_file(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!("vp-bus-{tag}-{}-{}.json", std::process::id(), uid("t")))
    }

    fn env_with(peers_file: PathBuf, disable_cli_wake: bool) -> BusEnv {
        BusEnv { peers_file, disable_cli_wake }
    }

    fn no_peers(disable_cli_wake: bool) -> BusEnv {
        env_with(PathBuf::from("/nonexistent/edgedock/peers.json"), disable_cli_wake)
    }

    #[test]
    fn normalizes_peer_names() {
        assert_eq!(normalize_peer("@Claude"), "claude");
        assert_eq!(normalize_peer("  @@fable-5 "), "claude");
        assert_eq!(normalize_peer("GPT-6"), "codex");
        assert_eq!(normalize_peer("Antigravity"), "gemini");
        assert_eq!(normalize_peer("agy"), "gemini");
        assert_eq!(normalize_peer("*"), "all");
        assert_eq!(normalize_peer("broadcast"), "all");
        assert_eq!(normalize_peer("allies"), "allies");
        assert_eq!(normalize_peer("我"), "human");
        assert_eq!(normalize_peer("User"), "human");
        assert_eq!(normalize_peer("Local-Qwen"), "local-qwen");
        assert_eq!(normalize_peer("  "), "");
    }

    #[test]
    fn rejects_bad_payloads() {
        let shared = shared();
        let env = no_peers(true);
        let err = |p: Value| send_with_env(&shared, &p, &env).unwrap_err();
        assert_eq!(err(json!([])), "Bus 消息载荷必须为 JSON 对象");
        assert_eq!(err(Value::Null), "Bus 消息载荷必须为 JSON 对象");
        assert_eq!(err(json!({ "to": "codex", "content": "x" })), "from 不能为空");
        assert_eq!(err(json!({ "from": "claude", "content": "x" })), "to 不能为空");
        assert_eq!(err(json!({ "from": "claude", "to": "codex", "content": "  " })), "content 不能为空");
        assert_eq!(err(json!({ "from": "claude", "to": "codex", "content": 5 })), "content 不能为空");
        assert_eq!(
            err(json!({ "from": "claude", "to": "codex", "content": "x".repeat(8001) })),
            "content 不能超过 8000 字符"
        );
        assert_eq!(lock(&shared).state.arr("agentMessages").len(), 0);
    }

    /// The flow of e2e test 11: review with wake disabled, read receipts, broadcast.
    #[test]
    fn routes_messages_with_read_receipts_and_wake_fallback() {
        let shared = shared();
        let env = no_peers(true);
        let sent = send_with_env(
            &shared,
            &json!({ "from": "@claude", "to": "@codex", "kind": "review", "content": " Please review PR #42 ", "wake": true }),
            &env,
        )
        .expect("send");
        assert_eq!(sent.at("ok"), &json!(true));
        assert_eq!(sent.s("wakeStatus"), "unavailable");
        let msg = sent.at("message");
        let keys: Vec<&str> = msg.as_object().map(|m| m.keys().map(String::as_str).collect()).unwrap_or_default();
        assert_eq!(keys, ["id", "from", "to", "content", "kind", "readBy", "wakeStatus", "createdAt", "wakeOutput"]);
        assert_eq!(msg.s("content"), "Please review PR #42");
        assert_eq!(msg.s("wakeOutput"), "codex 未检测到独立 CLI，消息已入队，请在对应会话读取收件箱");
        assert_eq!(msg.at("readBy"), &json!(["claude"]));

        {
            let store = lock(&shared);
            // The queued copy carries the same wake result, and a review raises a toast.
            assert_eq!(store.state.arr("agentMessages")[0], *msg);
            let notif = &store.state.arr("notifications")[0];
            assert_eq!(notif.s("kind"), "review_ready");
            assert_eq!(notif.s("title"), "claude → codex (review)");
            assert_eq!(notif.s("message"), "Please review PR #42");
            assert_eq!(notif.s("trackId"), "bus");
            assert_eq!(notif.s("agentId"), "agent-master");
        }

        let inbox = read_bus_inbox(&mut lock(&shared), &json!({ "peer": "codex" }));
        assert_eq!(inbox.s("peer"), "codex");
        assert_eq!(inbox.at("count"), &json!(1));
        assert_eq!(inbox.arr("messages")[0].s("from"), "claude");
        assert_eq!(inbox.arr("messages")[0].at("readBy"), &json!(["claude", "codex"]));
        assert_eq!(read_bus_inbox(&mut lock(&shared), &json!({ "peer": "codex" })).at("count"), &json!(0));
        // Still there when read receipts are ignored; the sender never sees its own message.
        let again = read_bus_inbox(&mut lock(&shared), &json!({ "peer": "codex", "unreadOnly": false }));
        assert_eq!(again.at("count"), &json!(1));
        assert_eq!(read_bus_inbox(&mut lock(&shared), &json!({ "peer": "claude" })).at("count"), &json!(0));

        let broadcast = send_with_env(
            &shared,
            &json!({ "from": "codex", "to": "all", "kind": "reply", "content": "Review passed" }),
            &env,
        )
        .expect("broadcast");
        assert_eq!(broadcast.s("wakeStatus"), "none");
        assert!(broadcast.at("message").get("wakeOutput").is_none());

        // markRead:false leaves the message unread.
        let peek = read_bus_inbox(&mut lock(&shared), &json!({ "peer": "gemini", "markRead": false }));
        assert_eq!(peek.at("count"), &json!(1));
        let gemini = read_bus_inbox(&mut lock(&shared), &json!({ "peer": "gemini" }));
        assert_eq!(gemini.at("count"), &json!(1));
        assert_eq!(gemini.arr("messages")[0].s("content"), "Review passed");

        // peer "all" (the default) lists everything and marks nothing.
        let everything = read_bus_inbox(&mut lock(&shared), &Value::Null);
        assert_eq!(everything.s("peer"), "all");
        assert_eq!(everything.at("count"), &json!(2));
        let first_id = everything.arr("messages")[0].s("id").to_string();
        let since = read_bus_inbox(&mut lock(&shared), &json!({ "sinceId": first_id, "limit": 1 }));
        assert_eq!(since.at("count"), &json!(1));
        assert_eq!(since.arr("messages")[0].s("content"), "Review passed");

        let listed = list_bus_messages(&lock(&shared), &json!({ "peer": "gemini" }));
        assert_eq!(listed.arr("messages").len(), 1);
        let listed = list_bus_messages(&lock(&shared), &json!({ "limit": 1 }));
        assert_eq!(listed.arr("messages").len(), 1);
        assert_eq!(listed.arr("messages")[0].s("content"), "Review passed");
        for peer in ["claude", "gemini", "codex"] {
            assert!(listed.at("capabilities").at(peer).at("installed").is_boolean());
        }

        // Waking "all" / "human" is never possible.
        let human = send_with_env(&shared, &json!({ "from": "codex", "to": "我", "content": "hi", "wake": 1 }), &env)
            .expect("send");
        assert_eq!(human.s("wakeStatus"), "unavailable");
        assert_eq!(human.at("message").s("wakeOutput"), "目标 human 不支持 CLI 唤醒，消息已入队");
    }

    #[test]
    fn keeps_only_the_last_200_messages() {
        let shared = shared();
        let env = no_peers(true);
        for i in 0..205 {
            send_with_env(&shared, &json!({ "from": "claude", "to": "codex", "content": format!("m{i}") }), &env)
                .expect("send");
        }
        let store = lock(&shared);
        let messages = store.state.arr("agentMessages");
        assert_eq!(messages.len(), 200);
        assert_eq!(messages[0].s("content"), "m5");
        assert_eq!(messages[199].s("content"), "m204");
    }

    #[test]
    fn peers_file_round_trip() {
        let file = temp_file("peers");
        assert!(load_custom_peers_from(&file).is_empty());
        assert_eq!(save_custom_peers_to(&file, &json!({ "peers": [] })).unwrap_err(), "peers 必须为数组");

        save_custom_peers_to(
            &file,
            &json!([
                { "name": " @Local-Qwen ", "type": "ollama", "baseUrl": " http://127.0.0.1:1/v1 ", "model": "qwen2.5-coder:32b" },
                { "name": "my-tool", "type": "cli", "command": " echo ", "args": ["-n", 3, "{{prompt}}"] },
                { "name": "weird", "type": "nope", "apiKey": "${HOME}" },
                { "name": "   " },
                { "type": "cli" },
                null,
                "x"
            ]),
        )
        .expect("save");
        let raw = std::fs::read_to_string(&file).expect("read");
        assert!(raw.starts_with("{\n  \"peers\": [\n    {\n      \"name\": \"local-qwen\","));
        assert!(raw.ends_with("}\n"));

        let peers = load_custom_peers_from(&file);
        assert_eq!(
            peers,
            vec![
                json!({ "name": "local-qwen", "type": "ollama", "baseUrl": "http://127.0.0.1:1/v1", "model": "qwen2.5-coder:32b" }),
                json!({ "name": "my-tool", "type": "cli", "command": "echo", "args": ["-n", "3", "{{prompt}}"] }),
                // Saved type falls back to "ollama"; on load the default URL applies to it.
                json!({ "name": "weird", "type": "ollama", "baseUrl": "http://127.0.0.1:11434/v1", "apiKey": "${HOME}" }),
            ]
        );

        let caps = capabilities_with(&peers);
        let keys: Vec<&str> = caps.as_object().map(|m| m.keys().map(String::as_str).collect()).unwrap_or_default();
        assert_eq!(keys, ["claude", "gemini", "codex", "local-qwen", "my-tool", "weird"]);
        assert_eq!(
            caps.at("local-qwen"),
            &json!({ "installed": true, "bin": "http://127.0.0.1:1/v1", "mode": "bus+wake", "type": "ollama", "model": "qwen2.5-coder:32b" })
        );
        assert_eq!(caps.at("my-tool").s("mode"), "bus+wake");
        assert_eq!(caps.at("my-tool").s("type"), "cli");
        assert!(caps.at("my-tool").s("bin").ends_with("/echo"));

        // Garbage in the file is an empty list, never a panic.
        std::fs::write(&file, "{ not json").expect("write");
        assert!(load_custom_peers_from(&file).is_empty());
        std::fs::write(&file, "42").expect("write");
        assert!(load_custom_peers_from(&file).is_empty());
        std::fs::write(&file, r#"{"peers":[{"name":"p","type":"openai"}]}"#).expect("write");
        let peers = load_custom_peers_from(&file);
        assert_eq!(peers, vec![json!({ "name": "p", "type": "openai" })]);
        assert_eq!(capabilities_with(&peers).at("p"), &json!({ "installed": false, "bin": null, "mode": "bus-only", "type": "openai" }));
        let _ = std::fs::remove_file(&file);
    }

    /// A one-request-at-a-time OpenAI-compatible mock. Returns its base URL.
    fn mock_chat_server(status_line: &'static str, body: &'static str) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten().take(4) {
                let mut stream = stream;
                let mut request: Vec<u8> = Vec::new();
                let mut chunk = [0u8; 4096];
                // Read headers, then the announced body.
                loop {
                    let n = stream.read(&mut chunk).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    request.extend_from_slice(&chunk[..n]);
                    let text = String::from_utf8_lossy(&request).to_string();
                    if let Some(head_end) = text.find("\r\n\r\n") {
                        let length = text[..head_end]
                            .lines()
                            .find_map(|l| l.to_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap_or(0)))
                            .unwrap_or(0);
                        if request.len() >= head_end + 4 + length {
                            break;
                        }
                    }
                }
                let text = String::from_utf8_lossy(&request).to_string();
                let ok = text.starts_with("POST /v1/chat/completions ") && text.contains("Check auth.ts");
                let (line, payload) = if ok { (status_line, body) } else { ("HTTP/1.1 404 Not Found", "") };
                let _ = write!(
                    stream,
                    "{line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                    payload.len()
                );
            }
        });
        format!("http://127.0.0.1:{port}/v1")
    }

    /// The flow of e2e test 12: an Ollama-compatible peer from peers.json wakes and replies,
    /// even with CLI wakes disabled.
    #[test]
    fn custom_http_peer_wakes_and_replies() {
        let base_url = mock_chat_server(
            "HTTP/1.1 200 OK",
            r#"{"choices":[{"message":{"content":" Local Qwen: LGTM, 0 issues found. "}}]}"#,
        );
        let file = temp_file("http");
        save_custom_peers_to(
            &file,
            &json!([{ "name": "local-qwen", "type": "ollama", "baseUrl": format!("{base_url}/"), "model": "qwen2.5-coder:32b" }]),
        )
        .expect("save");
        let shared = shared();
        let env = env_with(file.clone(), true);

        let res = send_with_env(
            &shared,
            &json!({ "from": "claude", "to": "local-qwen", "kind": "review", "content": "Check auth.ts", "wake": true, "waitSeconds": 5, "trackId": "track-1" }),
            &env,
        )
        .expect("send");
        assert_eq!(res.s("wakeStatus"), "completed");
        assert_eq!(res.at("message").s("wakeOutput"), "Local Qwen: LGTM, 0 issues found.");
        let reply = res.at("reply");
        assert_eq!(reply.s("content"), "Local Qwen: LGTM, 0 issues found.");
        assert_eq!(reply.s("from"), "local-qwen");
        assert_eq!(reply.s("to"), "claude");
        assert_eq!(reply.s("kind"), "reply");
        assert_eq!(reply.s("replyToId"), res.at("message").s("id"));
        assert_eq!(reply.s("trackId"), "track-1");
        assert_eq!(reply.at("readBy"), &json!(["local-qwen"]));
        let keys: Vec<&str> = res.as_object().map(|m| m.keys().map(String::as_str).collect()).unwrap_or_default();
        assert_eq!(keys, ["ok", "message", "wakeStatus", "reply"]);
        {
            let store = lock(&shared);
            let messages = store.state.arr("agentMessages");
            assert_eq!(messages.len(), 2);
            assert_eq!(messages[0].s("wakeStatus"), "completed");
            assert_eq!(&messages[1], reply);
            assert_eq!(store.state.arr("notifications")[0].s("trackId"), "track-1");
        }
        let inbox = read_bus_inbox(&mut lock(&shared), &json!({ "peer": "claude" }));
        assert_eq!(inbox.at("count"), &json!(1));

        // Without waitSeconds the call returns at once and the wake finishes in the background.
        let res = send_with_env(
            &shared,
            &json!({ "from": "claude", "to": "local-qwen", "content": "Check auth.ts", "wake": true }),
            &env,
        )
        .expect("send");
        assert_eq!(res.s("wakeStatus"), "dispatched");
        assert!(res.get("reply").is_none());
        let id = res.at("message").s("id").to_string();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let status = {
                let store = lock(&shared);
                store.state.arr("agentMessages").iter().find(|m| m.s("id") == id).map(|m| m.s("wakeStatus").to_string())
            };
            if status.as_deref() == Some("completed") {
                break;
            }
            assert!(Instant::now() < deadline, "background wake never completed: {status:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = std::fs::remove_file(&file);
    }

    #[test]
    fn http_peer_failures_are_recorded() {
        let base_url = mock_chat_server("HTTP/1.1 500 Internal Server Error", "{}");
        let file = temp_file("http-fail");
        save_custom_peers_to(
            &file,
            &json!([
                { "name": "broken", "type": "openai", "baseUrl": base_url },
                { "name": "gone", "type": "openai", "baseUrl": "http://127.0.0.1:9/v1" }
            ]),
        )
        .expect("save");
        let shared = shared();
        let env = env_with(file.clone(), false);
        let res = send_with_env(
            &shared,
            &json!({ "from": "claude", "to": "broken", "content": "Check auth.ts", "wake": true, "waitSeconds": 5 }),
            &env,
        )
        .expect("send");
        assert_eq!(res.s("wakeStatus"), "failed");
        assert_eq!(res.at("message").s("wakeOutput"), "HTTP 500");
        assert!(res.get("reply").is_none());

        let res = send_with_env(
            &shared,
            &json!({ "from": "claude", "to": "gone", "content": "Check auth.ts", "wake": true, "waitSeconds": 5 }),
            &env,
        )
        .expect("send");
        assert_eq!(res.s("wakeStatus"), "failed");
        assert!(!res.at("message").s("wakeOutput").is_empty());
        let _ = std::fs::remove_file(&file);
    }

    #[test]
    fn custom_cli_peer_wakes_and_respects_the_disable_switch() {
        let file = temp_file("cli");
        save_custom_peers_to(
            &file,
            &json!([
                { "name": "echoer", "type": "cli", "command": "echo", "args": ["got:", "{{prompt}}"] },
                { "name": "appender", "type": "cli", "command": "echo", "args": ["-n"] },
                { "name": "failer", "type": "cli", "command": "false" },
                { "name": "missing", "type": "cli", "command": "edgedock-no-such-binary" }
            ]),
        )
        .expect("save");
        let shared = shared();
        let env = env_with(file.clone(), false);
        let send = |to: &str, env: &BusEnv| {
            send_with_env(
                &shared,
                &json!({ "from": "gemini", "to": to, "kind": "handoff", "content": "ship it", "wake": true, "waitSeconds": 10, "cwd": "/nonexistent-dir" }),
                env,
            )
            .expect("send")
        };

        let res = send("echoer", &env);
        assert_eq!(res.s("wakeStatus"), "completed");
        assert_eq!(
            res.at("reply").s("content"),
            "got: [EdgeDock Bus from @gemini · kind=handoff] 请直接针对以下协作消息给出精简结论（只输出关键结果，不要过程废话）：\n\nship it"
        );
        assert_eq!(res.at("message").s("cwd"), "/nonexistent-dir");

        // No placeholder: the prompt is appended as the last argument.
        let res = send("appender", &env);
        assert_eq!(res.s("wakeStatus"), "completed");
        assert!(res.at("reply").s("content").ends_with("ship it"));

        let res = send("failer", &env);
        assert_eq!(res.s("wakeStatus"), "failed");
        assert!(res.at("message").s("wakeOutput").starts_with("Command failed: "));
        assert!(res.get("reply").is_none());

        let res = send("missing", &env);
        assert_eq!(res.s("wakeStatus"), "unavailable");

        // EDGEDOCK_DISABLE_WAKE=1 blocks CLI wakes, custom ones included.
        let res = send("echoer", &env_with(file.clone(), true));
        assert_eq!(res.s("wakeStatus"), "unavailable");
        assert_eq!(res.at("message").s("wakeOutput"), "echoer 未检测到独立 CLI，消息已入队，请在对应会话读取收件箱");
        let _ = std::fs::remove_file(&file);
    }

    #[test]
    fn cli_runner_times_out_and_reports_stderr() {
        let cwd = std::env::temp_dir();
        let started = Instant::now();
        let err = run_cli_peer("/bin/sleep", &["5".to_string()], &cwd, Duration::from_millis(200), &|| false).unwrap_err();
        assert!(started.elapsed() < Duration::from_secs(4));
        assert_eq!(err, "超过 0 秒没有完成，已停止");
        let err = run_cli_peer("/bin/sh", &["-c".to_string(), "echo boom >&2; exit 3".to_string()], &cwd, Duration::from_secs(5), &|| false)
            .unwrap_err();
        assert_eq!(err.trim(), "boom");
        let out = run_cli_peer("/bin/sh", &["-c".to_string(), "echo ' ok '".to_string()], &cwd, Duration::from_secs(5), &|| false);
        assert_eq!(out, Ok("ok".to_string()));
        // Time spent waiting for the user does not count.
        let started = Instant::now();
        let user_away = || started.elapsed() < Duration::from_millis(1500);
        let out = run_cli_peer("/bin/sh", &["-c".to_string(), "sleep 1.8; echo ok".to_string()], &cwd, Duration::from_millis(1200), &user_away);
        assert_eq!(out.as_deref(), Ok("ok"));
        assert!(run_cli_peer("/nonexistent/bin/x", &[], &cwd, Duration::from_secs(1), &|| false).is_err());
    }

    #[test]
    fn a_wake_checks_the_folder_first() {
        let codex = build_wake_args("codex", "hi", None, Path::new("/tmp"));
        assert_eq!((&codex[..2], codex.last().unwrap().as_str()), (&["exec".to_string(), "--skip-git-repo-check".to_string()][..], "hi"));
        let id = random_uuid().unwrap();
        assert_eq!((id.len(), id.as_bytes()[14]), (36, b'4'));
        let claude = build_wake_args("claude", "hi", Some(&id), Path::new("/tmp"));
        assert_eq!(claude[claude.len() - 4..], ["-p", "hi", "--session-id", id.as_str()]);
        assert!(claude.contains(&crate::agent_launch::scope_rule().to_string()));

        let dir = temp_file("folder");
        std::fs::create_dir(&dir).expect("dir");
        assert_eq!(check_folder(&dir).recv(), Ok(true));
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o000)).expect("chmod");
        assert_eq!(check_folder(&dir).recv(), Ok(false));

        // Refused: the wake says so instead of starting a CLI that would hang there.
        let file = temp_file("folder-peers");
        save_custom_peers_to(&file, &json!([{ "name": "echoer", "type": "cli", "command": "echo" }])).expect("save");
        let shared = shared();
        let payload = json!({ "from": "claude", "to": "echoer", "content": "x", "wake": true, "waitSeconds": 10, "cwd": dir.to_string_lossy() });
        let res = send_with_env(&shared, &payload, &env_with(file.clone(), false)).expect("send");
        assert_eq!(res.s("wakeStatus"), "failed");
        assert!(res.at("message").s("wakeOutput").contains("文件与文件夹"));

        // Not answered yet, then allowed: the same wake goes on.
        let (tx, rx) = mpsc::channel();
        let answer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            let _ = tx.send(true);
        });
        let job = WakeJob::Cli { bin: "/bin/echo".into(), args: vec!["done".into()], cwd: std::env::temp_dir(), session: None };
        assert_eq!(perform_wake(&shared, job, Some(rx), "none", "claude", "echoer", None).output, "done");
        answer.join().expect("join");

        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
        let _ = std::fs::remove_dir(&dir);
        let _ = std::fs::remove_file(&file);
    }

    #[test]
    fn expands_env_placeholders() {
        let home = std::env::var("HOME").unwrap_or_default();
        assert_eq!(expand_env_value("Bearer-${HOME}-x"), format!("Bearer-{home}-x"));
        assert_eq!(expand_env_value("${EDGEDOCK_SURELY_UNSET_VAR_42}"), "");
        assert_eq!(expand_env_value("${lower}"), "${lower}");
        assert_eq!(resolve_path(Path::new("/a/b/../c/./d.json")), PathBuf::from("/a/c/d.json"));
    }
}
