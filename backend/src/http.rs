//! HTTP + SSE server on 127.0.0.1 (port of `server/server.mjs`).
//!
//! A small thread-per-connection HTTP/1.1 server on `std::net`: the board has a handful of
//! local clients (the desktop shell, the MCP/CLI processes), so there is no need for an async
//! runtime. Every response is sent with `Connection: close`.
//!
//! Access control: the server only answers requests addressed to its own loopback host, and
//! rejects any request that carries an `Origin` other than the board's own page. Non-browser
//! clients (MCP, CLI, curl) send no `Origin` and are unaffected; a web page open in the user's
//! browser can no longer drive the board.

use crate::store::{Shared, Store};
use crate::util::{project_root, to_num, V};
use crate::{bus, dispatch, orchestrator, router, session_sync, telemetry, watcher};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Component, Path, PathBuf};
use std::sync::mpsc::RecvTimeoutError;
use std::sync::MutexGuard;
use std::time::{Duration, Instant};

const MAX_BODY_BYTES: usize = 2 * 1024 * 1024;
const MAX_HEADER_BYTES: usize = 64 * 1024;
fn body_too_large() -> String {
    crate::util::tr("请求体过大（超过 2MB 限制）", "Request body too large (over the 2 MB limit)").into()
}

/// Locks the store, recovering from a poisoned lock so one failed request cannot take the
/// whole board down.
pub(crate) fn lock(shared: &Shared) -> MutexGuard<'_, Store> {
    shared.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn is_local_telemetry_enabled() -> bool {
    match std::env::var("EDGEDOCK_TELEMETRY_ENABLED").as_deref() {
        Ok("0") => false,
        // A staged build keeps its own data file but still mirrors the real sessions.
        Ok("1") => true,
        _ => std::env::var_os("EDGEDOCK_DATA_FILE").map(|v| v.is_empty()).unwrap_or(true),
    }
}

/// Serves until the process is killed; returns the exit code on a fatal startup error.
pub fn serve() -> i32 {
    // `PORT` is exact (development, tests). Otherwise the default port, or any free one when
    // something else already has it; the port in use is written down for the MCP clients.
    let auto = crate::util::auto_port();
    let fixed: Option<u16> = std::env::var("PORT").ok().and_then(|p| p.parse().ok());
    // One board per data folder: a second one would load the same file and save over it.
    let _server_lock = if auto {
        let path = crate::util::server_lock_file();
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        match std::fs::OpenOptions::new().create(true).write(true).truncate(false).open(&path) {
            Ok(file) => match file.try_lock() {
                Ok(()) => Some(file),
                Err(_) => {
                    eprintln!("[server] a board for {} is already running", crate::util::data_dir().display());
                    return 0;
                }
            },
            Err(err) => {
                eprintln!("[server] cannot open {}: {err}", path.display());
                return 1;
            }
        }
    } else {
        None
    };
    let bound = match fixed {
        Some(port) => TcpListener::bind(("127.0.0.1", port)),
        None if auto => TcpListener::bind(("127.0.0.1", crate::util::DEFAULT_PORT))
            .or_else(|_| TcpListener::bind(("127.0.0.1", 0))),
        None => TcpListener::bind(("127.0.0.1", crate::util::DEFAULT_PORT)),
    };
    let listener = match bound {
        Ok(l) => l,
        Err(err) => {
            eprintln!("[server] cannot listen on 127.0.0.1:{}: {err}", fixed.unwrap_or(crate::util::DEFAULT_PORT));
            return 1;
        }
    };
    let port = listener.local_addr().map(|a| a.port()).unwrap_or(crate::util::DEFAULT_PORT);
    if auto {
        let port_file = crate::util::port_file();
        if let Err(err) = std::fs::write(&port_file, format!("{port}\n")) {
            eprintln!("[server] cannot write {}: {err}", port_file.display());
        }
    }
    eprintln!("[server] listening on http://127.0.0.1:{port}/");
    let mut store = Store::open();
    crate::permissions::clear_on_start(&mut store);
    crate::open_later::clear_on_start(&mut store);
    match store.state.s("uiLang") {
        "en" => crate::util::set_lang_en(true),
        "zh" => crate::util::set_lang_en(false),
        _ => {}
    }
    let shared: Shared = store.into_shared();
    let dist_dir = std::env::var_os("EDGEDOCK_DIST_DIR")
        .filter(|d| !d.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(crate::util::bundled_dist_dir)
        .unwrap_or_else(|| project_root().join("dist"));
    // Started by the desktop app: stdin is a pipe the app holds open for as long as it runs.
    // End of input means the app is gone (quit or crash), so the server goes too.
    if std::env::var("EDGEDOCK_PARENT_PIPE").as_deref() == Ok("1") {
        std::thread::spawn(|| {
            let _ = std::io::copy(&mut std::io::stdin().lock(), &mut std::io::sink());
            eprintln!("[server] desktop app closed; exiting");
            if crate::util::auto_port() {
                let _ = std::fs::remove_file(crate::util::port_file());
            }
            std::process::exit(0);
        });
    }

    if is_local_telemetry_enabled() {
        {
            let mut store = lock(&shared);
            telemetry::sync_local_telemetry_into_store(&mut store, &Value::Null);
            session_sync::sync_harness_session_into_store(&mut store, &Value::Null);
        }
        // Starts the first dispatch calibration, on its own thread.
        dispatch::calibrate_cache_profile(&Value::Null);
        let telemetry_store = shared.clone();
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_secs(10));
            guarded("telemetry", || {
                // Scan the logs without the lock; hold it only to apply the result.
                let collected = telemetry::collect_local_telemetry(&Value::Null);
                telemetry::apply_local_telemetry(&mut lock(&telemetry_store), &collected);
            });
        });
        // Antigravity does not report its quota on its own: ask its CLI every five minutes.
        std::thread::spawn(|| loop {
            guarded("agy-usage", || telemetry::refresh_agy_usage(60_000.0));
            std::thread::sleep(Duration::from_secs(300));
        });
        // Claude's official limits, read with the login Claude Code already keeps on this Mac.
        std::thread::spawn(|| loop {
            guarded("claude-usage", || telemetry::refresh_claude_usage(60_000.0));
            std::thread::sleep(Duration::from_secs(300));
        });
        // Codex asks again for trust in EdgeDock's hook after some updates: fix it, or say where.
        let trust_store = shared.clone();
        std::thread::spawn(move || crate::codex_trust::watch(trust_store));
        let poll_store = shared.clone();
        // Look for new log entries several times a second; do the full pass when something moved,
        // and every 3 s regardless (statuses also change with time alone).
        std::thread::spawn(move || {
            let (mut seen, mut last_full, mut agy_busy) = (0u64, Instant::now(), false);
            let mut last_away: Option<Instant> = None;
            loop {
                std::thread::sleep(Duration::from_millis(300));
                guarded("team", || crate::team::tend(&poll_store));
                let stamp = session_sync::activity_stamp();
                let full = last_full.elapsed() >= Duration::from_secs(if agy_busy { 1 } else { 3 });
                if stamp == seen && !full {
                    continue;
                }
                seen = stamp;
                guarded("task-watcher", || {
                    let mut store = lock(&poll_store);
                    if full {
                        last_full = Instant::now();
                        watcher::poll_task_watchers(&mut store, None);
                    }
                    session_sync::sync_harness_session_into_store(&mut store, &Value::Null);
                    agy_busy = session_sync::antigravity_busy(&store.state);
                    if last_away.map_or(true, |t| t.elapsed() >= Duration::from_secs(5)) {
                        last_away = Some(Instant::now());
                        if session_sync::mark_put_away(&mut store.state) {
                            store.broadcast_state();
                        }
                    }
                    if crate::permissions::tidy(&mut store) {
                        store.broadcast_state();
                    }
                });
            }
        });
    }

    println!("EdgeDock listening at http://127.0.0.1:{port}");
    for conn in listener.incoming() {
        let Ok(stream) = conn else { continue };
        let shared = shared.clone();
        let dist_dir = dist_dir.clone();
        let spawned = std::thread::Builder::new()
            .name("edgedock-conn".into())
            .spawn(move || handle_connection(stream, &shared, &dist_dir, port));
        if let Err(err) = spawned {
            eprintln!("[server] cannot start connection thread: {err}");
        }
    }
    0
}

/// Runs a background tick, logging (instead of dying) if it panics.
fn guarded(label: &str, f: impl FnOnce()) {
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).is_err() {
        eprintln!("[{label}] tick failed");
    }
}

// ---------------------------------------------------------------------------
// Request parsing
// ---------------------------------------------------------------------------

struct Request {
    method: String,
    path: String,
    query: Vec<(String, String)>,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    fn query(&self, name: &str) -> Option<&str> {
        self.query.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }

    /// JS `readBody`: empty body is `{}`, anything else must be JSON.
    fn json(&self) -> Result<Value, String> {
        let raw = String::from_utf8_lossy(&self.body);
        let raw = raw.trim();
        if raw.is_empty() {
            return Ok(json!({}));
        }
        serde_json::from_str(raw).map_err(|err| format!("Invalid JSON body: {err}"))
    }
}

enum ReadError {
    /// The peer closed or sent something that is not HTTP; nothing to answer.
    Drop,
    /// Answer `400 { error }`.
    Bad(String),
}

fn read_request(reader: &mut BufReader<TcpStream>) -> Result<Request, ReadError> {
    let mut head_bytes = 0usize;
    let mut line = String::new();
    let mut read_line = |reader: &mut BufReader<TcpStream>, line: &mut String| -> Result<(), ReadError> {
        line.clear();
        let mut buf = Vec::new();
        let n = reader
            .by_ref()
            .take((MAX_HEADER_BYTES - head_bytes.min(MAX_HEADER_BYTES)) as u64 + 1)
            .read_until(b'\n', &mut buf)
            .map_err(|_| ReadError::Drop)?;
        head_bytes += n;
        if n == 0 || head_bytes > MAX_HEADER_BYTES {
            return Err(ReadError::Drop);
        }
        line.push_str(String::from_utf8_lossy(&buf).trim_end_matches(['\r', '\n']));
        Ok(())
    };

    read_line(reader, &mut line)?;
    let mut parts = line.split_whitespace();
    let method = parts.next().ok_or(ReadError::Drop)?.to_ascii_uppercase();
    let target = parts.next().ok_or(ReadError::Drop)?.to_string();

    let mut headers = Vec::new();
    loop {
        read_line(reader, &mut line)?;
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            headers.push((name.trim().to_string(), value.trim().to_string()));
        }
    }

    let header = |name: &str| {
        headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v): &(String, String)| v.as_str())
    };
    let chunked = header("transfer-encoding")
        .map(|v| v.to_ascii_lowercase().contains("chunked"))
        .unwrap_or(false);
    let mut body = Vec::new();
    if chunked {
        loop {
            let mut size_line = Vec::new();
            reader.read_until(b'\n', &mut size_line).map_err(|_| ReadError::Drop)?;
            let size_text = String::from_utf8_lossy(&size_line);
            let size_text = size_text.trim().split(';').next().unwrap_or("").trim().to_string();
            let size = usize::from_str_radix(&size_text, 16).map_err(|_| ReadError::Drop)?;
            if size == 0 {
                // Trailers (if any) up to the blank line.
                loop {
                    let mut trailer = Vec::new();
                    let n = reader.read_until(b'\n', &mut trailer).map_err(|_| ReadError::Drop)?;
                    if n == 0 || trailer == b"\r\n" || trailer == b"\n" {
                        break;
                    }
                }
                break;
            }
            if body.len() + size > MAX_BODY_BYTES {
                return Err(ReadError::Bad(body_too_large()));
            }
            let start = body.len();
            body.resize(start + size, 0);
            reader.read_exact(&mut body[start..]).map_err(|_| ReadError::Drop)?;
            let mut crlf = [0u8; 2];
            reader.read_exact(&mut crlf).map_err(|_| ReadError::Drop)?;
        }
    } else if let Some(len) = header("content-length") {
        let len: usize = len.trim().parse().map_err(|_| ReadError::Drop)?;
        if len > MAX_BODY_BYTES {
            return Err(ReadError::Bad(body_too_large()));
        }
        body.resize(len, 0);
        reader.read_exact(&mut body).map_err(|_| ReadError::Drop)?;
    }

    let (raw_path, raw_query) = match target.split_once('?') {
        Some((p, q)) => (p, q),
        None => (target.as_str(), ""),
    };
    // Absolute-form targets (`GET http://host/path`) are reduced to their path.
    let raw_path = match raw_path.find("://") {
        Some(idx) => raw_path[idx + 3..].find('/').map(|i| &raw_path[idx + 3 + i..]).unwrap_or("/"),
        None => raw_path,
    };
    let query = raw_query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            (percent_decode(k, true), percent_decode(v, true))
        })
        .collect();

    Ok(Request { method, path: raw_path.to_string(), query, headers, body })
}

/// `decodeURIComponent` (and `+` → space for query strings). Invalid escapes are kept verbatim.
pub(crate) fn percent_decode(input: &str, plus_as_space: bool) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' => {
                let hex = input.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok());
                match hex {
                    Some(byte) => {
                        out.push(byte);
                        i += 3;
                    }
                    None => {
                        out.push(b'%');
                        i += 1;
                    }
                }
            }
            b'+' if plus_as_space => {
                out.push(b' ');
                i += 1;
            }
            byte => {
                out.push(byte);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

// ---------------------------------------------------------------------------
// Access control
// ---------------------------------------------------------------------------

fn loopback_authorities(port: u16) -> [String; 3] {
    [format!("127.0.0.1:{port}"), format!("localhost:{port}"), format!("[::1]:{port}")]
}

/// The request must be addressed to the board's own loopback host (this defeats DNS rebinding)
/// and, if it comes from a browser page, that page must be the board itself.
fn is_request_allowed(req: &Request, port: u16) -> bool {
    let authorities = loopback_authorities(port);
    match req.header("host") {
        Some(host) if authorities.iter().any(|a| a.eq_ignore_ascii_case(host)) => {}
        _ => return false,
    }
    match req.header("origin") {
        None => true,
        Some(origin) => {
            let origin = origin.trim_end_matches('/');
            authorities.iter().any(|a| origin.eq_ignore_ascii_case(&format!("http://{a}")))
                || extra_allowed_origins().iter().any(|o| o.eq_ignore_ascii_case(origin))
        }
    }
}

/// `EDGEDOCK_ALLOWED_ORIGINS` (comma separated) lets a developer admit e.g. the Vite dev server.
fn extra_allowed_origins() -> Vec<String> {
    std::env::var("EDGEDOCK_ALLOWED_ORIGINS")
        .unwrap_or_default()
        .split(',')
        .map(|o| o.trim().trim_end_matches('/').to_string())
        .filter(|o| !o.is_empty())
        .collect()
}

// ---------------------------------------------------------------------------
// Responses
// ---------------------------------------------------------------------------

enum Reply {
    Json(u16, Value),
    Markdown(String),
    File(PathBuf),
    Text(u16, &'static str, String),
    Empty(u16),
    /// The handler already wrote to the stream (SSE).
    Streamed,
}

fn status_text(status: u16) -> &'static str {
    match status {
        200 => "OK",
        204 => "No Content",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        _ => "Internal Server Error",
    }
}

fn write_response(
    stream: &mut TcpStream,
    status: u16,
    headers: &[(&str, &str)],
    body: &[u8],
) -> std::io::Result<()> {
    let mut head = format!("HTTP/1.1 {status} {}\r\n", status_text(status));
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str(&format!("Content-Length: {}\r\nConnection: close\r\n\r\n", body.len()));
    stream.write_all(head.as_bytes())?;
    stream.write_all(body)?;
    stream.flush()
}

fn send(stream: &mut TcpStream, reply: Reply) {
    let _ = match reply {
        Reply::Json(status, data) => write_response(
            stream,
            status,
            &[("Content-Type", "application/json; charset=utf-8"), ("Cache-Control", "no-store")],
            data.to_string().as_bytes(),
        ),
        Reply::Markdown(md) => write_response(
            stream,
            200,
            &[
                ("Content-Type", "text/markdown; charset=utf-8"),
                ("Content-Disposition", "attachment; filename=\"edgedock-roadmap.md\""),
                ("Cache-Control", "no-store"),
            ],
            md.as_bytes(),
        ),
        Reply::File(path) => match std::fs::read(&path) {
            Ok(bytes) => write_response(stream, 200, &[("Content-Type", mime_type(&path))], &bytes),
            Err(_) => write_response(stream, 500, &[], b"Internal Server Error"),
        },
        Reply::Text(status, content_type, text) => {
            write_response(stream, status, &[("Content-Type", content_type)], text.as_bytes())
        }
        Reply::Empty(status) => write_response(stream, status, &[], b""),
        Reply::Streamed => Ok(()),
    };
}

fn mime_type(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()).unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "application/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "md" | "txt" => "text/plain; charset=utf-8",
        "pdf" => "application/pdf",
        "ico" => "image/x-icon",
        _ => "application/octet-stream",
    }
}

fn serve_static(dist_dir: &Path, pathname: &str) -> Reply {
    if !dist_dir.is_dir() {
        return Reply::Text(
            200,
            "text/plain; charset=utf-8",
            "EdgeDock API server running. Run `npm run build` to build the frontend.".into(),
        );
    }
    let relative = percent_decode(pathname.trim_start_matches('/'), false);
    let mut file_path = dist_dir.to_path_buf();
    for component in Path::new(&relative).components() {
        match component {
            Component::Normal(part) => file_path.push(part),
            Component::CurDir => {}
            // `..`, absolute or prefixed paths never leave the dist directory.
            _ => return Reply::Text(403, "text/plain; charset=utf-8", "Forbidden".into()),
        }
    }
    if relative.is_empty() || !file_path.is_file() {
        file_path = dist_dir.join("index.html");
    }
    Reply::File(file_path)
}

// ---------------------------------------------------------------------------
// Connection handling and routing
// ---------------------------------------------------------------------------

fn handle_connection(stream: TcpStream, shared: &Shared, dist_dir: &Path, port: u16) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
    let _ = stream.set_nodelay(true);
    let Ok(mut writer) = stream.try_clone() else { return };
    let mut reader = BufReader::new(stream);
    let req = match read_request(&mut reader) {
        Ok(req) => req,
        Err(ReadError::Bad(message)) => return send(&mut writer, Reply::Json(400, json!({ "error": message }))),
        Err(ReadError::Drop) => return,
    };

    if !is_request_allowed(&req, port) {
        return send(&mut writer, Reply::Json(403, json!({ "error": "Forbidden" })));
    }
    if req.method == "OPTIONS" {
        return send(&mut writer, Reply::Empty(204));
    }

    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        route(&req, shared, dist_dir, &mut writer)
    }));
    let reply = match outcome {
        Ok(Ok(reply)) => reply,
        Ok(Err(message)) => {
            eprintln!("[api] error: {} {}: {message}", req.method, req.path);
            Reply::Json(400, json!({ "error": if message.is_empty() { "Bad Request".to_string() } else { message } }))
        }
        Err(_) => {
            eprintln!("[api] handler failed: {} {}", req.method, req.path);
            Reply::Json(500, json!({ "error": "Internal Server Error" }))
        }
    };
    send(&mut writer, reply);
}

/// Matches `/api/<prefix>/<id>[/<suffix>]` and returns the decoded id.
fn path_param(pathname: &str, prefix: &str, suffix: &str) -> Option<String> {
    let rest = pathname.strip_prefix(prefix)?;
    let id = if suffix.is_empty() { rest } else { rest.strip_suffix(suffix)? };
    if id.is_empty() || id.contains('/') {
        return None;
    }
    Some(percent_decode(id, false))
}

fn ok(value: Value) -> Result<Reply, String> {
    Ok(Reply::Json(200, value))
}

fn route(req: &Request, shared: &Shared, dist_dir: &Path, writer: &mut TcpStream) -> Result<Reply, String> {
    let path = req.path.as_str();
    let get = req.method == "GET";
    let post = req.method == "POST";

    if get && path == "/api/state" {
        return ok(lock(shared).state.clone());
    }
    // Permission requests from the Claude Code / Codex hook (see permissions.rs).
    if post && path == "/api/permissions" {
        return ok(crate::permissions::create(&mut lock(shared), &req.json()?));
    }
    if post && path == "/api/permissions/decide" {
        let body = req.json()?;
        if body.s("id").starts_with("agy:") {
            session_sync::answer_antigravity_permission(body.s("id"), body.s("behavior") == "allow")?;
            session_sync::sync_harness_session_into_store(&mut lock(shared), &Value::Null);
            return ok(json!({ "ok": true }));
        }
        return ok(crate::permissions::decide(&mut lock(shared), &body)?);
    }
    if post && path == "/api/permissions/withdraw" {
        return ok(crate::permissions::withdraw(&mut lock(shared), req.json()?.s("id")));
    }
    if get && path == "/api/permissions/status" {
        let id = req.query("id").unwrap_or("").to_string();
        return ok(crate::permissions::status(&mut lock(shared), &id));
    }
    // Lets a client tell this board from some other server that took over a port.
    // The page says which language it shows; texts the backend writes follow it.
    if post && path == "/api/lang" {
        let en = req.json()?.s("lang") == "en";
        crate::util::set_lang_en(en);
        let mut store = lock(shared);
        if store.state.s("uiLang") != if en { "en" } else { "zh" } {
            store.state.set("uiLang", if en { "en" } else { "zh" });
            store.save();
        }
        return ok(json!({ "ok": true }));
    }
    if get && path == "/api/whoami" {
        return ok(serde_json::json!({
            "app": "edgedock",
            "dataDir": crate::util::data_dir().canonicalize().unwrap_or_else(|_| crate::util::data_dir()).to_string_lossy(),
        }));
    }

    if get && path == "/api/bus/capabilities" {
        return ok(bus::get_bus_capabilities());
    }
    if get && path == "/api/bus/peers" {
        let peers: Vec<Value> = bus::load_custom_peers()
            .into_iter()
            .map(|mut peer| {
                if peer.t("apiKey") {
                    peer.set("apiKey", "***");
                }
                peer
            })
            .collect();
        return ok(json!({ "peers": peers }));
    }
    if post && path == "/api/bus/peers" {
        let body = req.json()?;
        let list = if body.is_array() { body } else { body.at("peers").clone() };
        bus::save_custom_peers(&list)?;
        return ok(json!({ "ok": true, "capabilities": bus::get_bus_capabilities() }));
    }
    if get && path == "/api/bus/messages" {
        let mut opts = json!({});
        if let Some(peer) = req.query("peer").filter(|p| !p.is_empty()) {
            opts.set("peer", peer);
        }
        if let Some(limit) = req.query("limit").filter(|l| !l.is_empty()) {
            opts.set("limit", crate::util::num(to_num(&Value::from(limit))));
        }
        return ok(bus::list_bus_messages(&lock(shared), &opts));
    }
    if post && path == "/api/bus/send" {
        return ok(bus::send_bus_message(shared, &req.json()?)?);
    }
    if post && path == "/api/bus/inbox" {
        let body = req.json()?;
        let wait_seconds = body.n("waitSeconds").clamp(0.0, 25.0);
        let deadline = Instant::now() + Duration::from_secs_f64(wait_seconds);
        loop {
            let result = bus::read_bus_inbox(&mut lock(shared), &body);
            if result.n("count") > 0.0 || Instant::now() >= deadline {
                return ok(result);
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    }

    if get && path == "/api/export" {
        let store = lock(shared);
        if req.query("format") == Some("md") {
            return Ok(Reply::Markdown(orchestrator::export_workspace_markdown(&store.state)));
        }
        return ok(store.state.clone());
    }

    if get && path == "/api/events" {
        stream_events(shared, writer);
        return Ok(Reply::Streamed);
    }

    if post && path == "/api/agents/lifecycle" {
        return ok(orchestrator::update_sub_agent_lifecycle(&mut lock(shared), &req.json()?)?);
    }

    if post {
        if let Some(id) = path_param(path, "/api/tracks/", "/fork") {
            return ok(orchestrator::fork_track(&mut lock(shared), &id, &req.json()?)?);
        }
        if let Some(id) = path_param(path, "/api/tracks/", "/restore") {
            return ok(orchestrator::restore_track(&mut lock(shared), &id)?);
        }
        if let Some(id) = path_param(path, "/api/tracks/", "/respond") {
            return ok(orchestrator::respond_to_track(&mut lock(shared), &id, &req.json()?)?);
        }
        if let Some(id) = path_param(path, "/api/tracks/", "/tasks") {
            return ok(orchestrator::add_task_to_track(&mut lock(shared), &id, &req.json()?)?);
        }
        if let Some(id) = path_param(path, "/api/tasks/", "/progress") {
            return ok(orchestrator::report_task_progress(&mut lock(shared), &id, &req.json()?)?);
        }
    }

    if post && path == "/api/workspace/init" {
        return ok(orchestrator::init_workspace(&mut lock(shared), &req.json()?)?);
    }
    if post && path == "/api/workspace/clear" {
        return ok(orchestrator::clear_workspace(&mut lock(shared))?);
    }
    if post && path == "/api/plans/quick-start" {
        return ok(orchestrator::quick_start_plan(&mut lock(shared), &req.json()?)?);
    }
    if post && path == "/api/tasks/watch/poll" {
        return ok(watcher::poll_task_watchers(&mut lock(shared), None));
    }
    if post && path == "/api/master/report" {
        return ok(orchestrator::post_master_report(&mut lock(shared), &req.json()?)?);
    }
    if post && path == "/api/master/answer" {
        return ok(orchestrator::answer_question(shared, &req.json()?)?);
    }
    if post && path == "/api/teams/start" {
        return ok(crate::team::start_team(shared, &req.json()?)?);
    }
    if post && path == "/api/teams/send" {
        return ok(crate::team::send_team_message(shared, &req.json()?)?);
    }
    if post && path == "/api/teams/invite" {
        return ok(crate::team::invite(shared, &req.json()?)?);
    }
    if post && path == "/api/teams/approve" {
        return ok(crate::team::approve(shared, &req.json()?)?);
    }
    if post && path == "/api/teams/news" {
        return ok(crate::team::news(shared, &req.json()?)?);
    }
    if post && path == "/api/teams/finish" {
        return ok(crate::team::finish_team(shared, &req.json()?)?);
    }
    if post && path == "/api/crew/list" {
        return ok(crate::crew::list(shared, &req.json()?)?);
    }
    if post && path == "/api/crew/role" {
        return ok(crate::crew::set_role(shared, &req.json()?)?);
    }
    if post && path == "/api/crew/link" {
        return ok(crate::crew::link(shared, &req.json()?)?);
    }
    if post && path == "/api/crew/send" {
        return ok(crate::crew::send(shared, &req.json()?)?);
    }
    if post && path == "/api/master/chat" {
        return ok(orchestrator::chat_with_master(shared, &req.json()?)?);
    }

    if post && path == "/api/org/departments" {
        return ok(orchestrator::create_department(&mut lock(shared), &req.json()?)?);
    }
    if post && path == "/api/org/channels" {
        return ok(orchestrator::create_comm_channel(&mut lock(shared), &req.json()?)?);
    }
    if post {
        if let Some(id) = path_param(path, "/api/org/channels/", "/toggle") {
            return ok(orchestrator::toggle_comm_channel(&mut lock(shared), &id)?);
        }
        if let Some(id) = path_param(path, "/api/org/channels/", "/delete") {
            return ok(orchestrator::delete_comm_channel(&mut lock(shared), &id)?);
        }
        if let Some(id) = path_param(path, "/api/org/agents/", "") {
            return ok(orchestrator::update_agent_org(&mut lock(shared), &id, &req.json()?)?);
        }
    }

    if post && path == "/api/settings" {
        return ok(orchestrator::update_settings(&mut lock(shared), &req.json()?)?);
    }
    if post && path == "/api/telemetry/refresh" {
        return ok(telemetry::sync_local_telemetry_into_store(&mut lock(shared), &Value::Null));
    }
    // A file or picture shown in a session's conversation: only those, nothing else on disk.
    if get && path == "/api/session-file" {
        let file = req.query("path").unwrap_or("").to_string();
        if !session_sync::is_shown_file(&lock(shared).state, &file) || !Path::new(&file).is_file() {
            return Ok(Reply::Empty(404));
        }
        return Ok(Reply::File(PathBuf::from(file)));
    }
    if post && path == "/api/session-file/open" {
        let body = req.json()?;
        let file = body.s("path").to_string();
        if !session_sync::is_shown_file(&lock(shared).state, &file) {
            return ok(json!({ "ok": false }));
        }
        if body.t("copy") {
            return ok(json!({ "ok": crate::links::copy(&file) }));
        }
        let mut cmd = std::process::Command::new("/usr/bin/open");
        if body.t("reveal") {
            cmd.arg("-R");
        }
        let opened = cmd.arg(&file).status().map(|s| s.success()).unwrap_or(false);
        return ok(json!({ "ok": opened }));
    }
    // A link or file path written in a conversation.
    if post && path == "/api/links/open" {
        let body = req.json()?;
        let (id, link, home) = (body.s("messageId"), body.s("link"), crate::util::home_dir());
        if body.s("action") == "copy" {
            let text = crate::links::copy_text(&lock(shared).state, id, link, &home);
            return ok(match text {
                Ok(t) if crate::links::copy(&t) => json!({ "ok": true }),
                Ok(_) => json!({ "ok": false, "reason": crate::util::tr("没能复制", "Could not copy it") }),
                Err(reason) => json!({ "ok": false, "reason": reason }),
            });
        }
        let target = if body.s("action") == "reveal" {
            crate::links::reveal(&lock(shared).state, id, link, &home)
        } else {
            crate::links::resolve(&lock(shared).state, id, link, &home)
        };
        return ok(match target {
            Ok(t) if crate::links::open(&t) => json!({ "ok": true }),
            Ok(_) => json!({ "ok": false, "reason": crate::util::tr("没能打开", "Could not open it") }),
            Err(reason) => json!({ "ok": false, "reason": reason }),
        });
    }
    // "回到原会话": open the session in the app it runs in.
    if post && path == "/api/sessions/open" {
        let body = req.json()?;
        // Antigravity has no link to one conversation: bring the app itself to the front.
        if body.s("sessionId").starts_with("agy-") {
            let opened = std::process::Command::new("/usr/bin/open")
                .args(["-b", "com.google.antigravity"])
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            return ok(json!({ "ok": opened }));
        }
        if let Some(answer) = crate::open_later::instead(shared, body.s("sessionId")) {
            return ok(answer);
        }
        let Some(url) = session_sync::native_open_url(body.s("sessionId")) else {
            return ok(json!({ "ok": false, "reason": crate::util::tr("这个会话所在的应用没有提供打开链接", "The app this session runs in has no link to open it") }));
        };
        let opened = std::process::Command::new("/usr/bin/open").arg(&url).status().map(|s| s.success()).unwrap_or(false);
        return ok(json!({ "ok": opened }));
    }
    // Opening the quota panel asks Antigravity again (at most once a minute); the answer
    // arrives with the next telemetry pass.
    if post && path == "/api/quota/refresh" {
        std::thread::spawn(|| guarded("agy-usage", || telemetry::refresh_agy_usage(60_000.0)));
        std::thread::spawn(|| guarded("claude-usage", || telemetry::refresh_claude_usage(60_000.0)));
        return ok(json!({ "ok": true }));
    }

    if get && path == "/api/routing" {
        let difficulty = req.query("difficulty").filter(|d| !d.is_empty()).unwrap_or("medium");
        let state = lock(shared).state.clone();
        let mut routing = router::recommend_sub_agent_routing(&state, difficulty);
        let mut options = json!({
            "routing": routing.clone(),
            "difficulty": difficulty,
            "title": req.query("title").unwrap_or(""),
            "filesCount": Value::Null,
        });
        if let Some(files) = req.query("filesCount").filter(|v| !v.is_empty()) {
            options.set("filesCount", crate::util::num(to_num(&Value::from(files))));
        }
        if let Some(c_main) = req.query("cMain").filter(|v| !v.is_empty()) {
            options.set("cMain", crate::util::num(to_num(&Value::from(c_main))));
        }
        let advice = dispatch::evaluate_cache_dispatch(&state, &options);
        routing.set("dispatch", advice);
        return ok(routing);
    }
    if post && path == "/api/dispatch/evaluate" {
        let body = req.json()?;
        let difficulty = body.opt_s("difficulty").unwrap_or("medium").to_string();
        let state = lock(shared).state.clone();
        let routing = router::recommend_sub_agent_routing(&state, &difficulty);
        let mut options = if body.is_object() { body } else { json!({}) };
        options.set("routing", routing.clone());
        options.set("difficulty", difficulty);
        let advice = dispatch::evaluate_cache_dispatch(&state, &options);
        return ok(json!({ "routing": routing, "dispatch": advice }));
    }
    if post && path == "/api/quota-balance/toggle" {
        let body = req.json()?;
        let mut store = lock(shared);
        let enabled = match body.at("enabled") {
            Value::Bool(flag) => *flag,
            _ => !store.state.t("quotaBalanceEnabled"),
        };
        store.state.set("quotaBalanceEnabled", enabled);
        store.broadcast_state();
        return ok(json!({
            "quotaBalanceEnabled": enabled,
            "routing": router::recommend_sub_agent_routing(&store.state, ""),
        }));
    }

    if post && path == "/api/reset" {
        let mut store = lock(shared);
        store.reset();
        if is_local_telemetry_enabled() {
            telemetry::sync_local_telemetry_into_store(&mut store, &Value::Null);
        }
        return ok(store.state.clone());
    }

    if path.starts_with("/api/") {
        return Ok(Reply::Json(404, json!({ "error": "Not Found" })));
    }
    Ok(serve_static(dist_dir, path))
}

/// Server-sent events: the full state first, then every store event, with a keepalive comment
/// every 15 s. Returns when the client goes away.
fn stream_events(shared: &Shared, writer: &mut TcpStream) {
    let head = "HTTP/1.1 200 OK\r\n\
                Content-Type: text/event-stream; charset=utf-8\r\n\
                Cache-Control: no-cache, no-transform\r\n\
                Connection: keep-alive\r\n\
                X-Accel-Buffering: no\r\n\r\n";
    // Snapshot and subscribe under one lock so no update can fall between the two.
    let (first, events) = {
        let mut store = lock(shared);
        (format!("event: state\ndata: {}\n\n", store.state), store.subscribe())
    };
    let _ = writer.set_write_timeout(Some(Duration::from_secs(20)));
    if writer.write_all(head.as_bytes()).is_err() || writer.write_all(first.as_bytes()).is_err() {
        return;
    }
    let _ = writer.flush();
    loop {
        let wrote = match events.recv_timeout(Duration::from_secs(15)) {
            Ok(frame) => writer.write_all(frame.as_bytes()),
            Err(RecvTimeoutError::Timeout) => writer.write_all(b": keepalive\n\n"),
            Err(RecvTimeoutError::Disconnected) => return,
        };
        if wrote.is_err() || writer.flush().is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(headers: &[(&str, &str)]) -> Request {
        Request {
            method: "POST".into(),
            path: "/api/reset".into(),
            query: Vec::new(),
            headers: headers.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            body: Vec::new(),
        }
    }

    #[test]
    fn allows_own_page_and_non_browser_clients() {
        assert!(is_request_allowed(&request(&[("Host", "127.0.0.1:3456")]), 3456));
        assert!(is_request_allowed(
            &request(&[("Host", "127.0.0.1:3456"), ("Origin", "http://127.0.0.1:3456")]),
            3456
        ));
        assert!(is_request_allowed(
            &request(&[("host", "localhost:3456"), ("origin", "http://localhost:3456")]),
            3456
        ));
    }

    #[test]
    fn rejects_foreign_pages_and_rebinding() {
        assert!(!is_request_allowed(
            &request(&[("Host", "127.0.0.1:3456"), ("Origin", "https://evil.example")]),
            3456
        ));
        assert!(!is_request_allowed(
            &request(&[("Host", "127.0.0.1:3456"), ("Origin", "null")]),
            3456
        ));
        assert!(!is_request_allowed(
            &request(&[("Host", "127.0.0.1:3456"), ("Origin", "http://127.0.0.1:9999")]),
            3456
        ));
        assert!(!is_request_allowed(&request(&[("Host", "evil.example:3456")]), 3456));
        assert!(!is_request_allowed(&request(&[]), 3456));
    }

    #[test]
    fn decodes_paths_and_queries() {
        assert_eq!(percent_decode("a%20b+c", true), "a b c");
        assert_eq!(percent_decode("a%20b+c", false), "a b+c");
        assert_eq!(percent_decode("100%", false), "100%");
        assert_eq!(percent_decode("%E4%B8%AD", false), "中");
        assert_eq!(path_param("/api/tracks/track-1/fork", "/api/tracks/", "/fork").as_deref(), Some("track-1"));
        assert_eq!(path_param("/api/tracks/a/b/fork", "/api/tracks/", "/fork"), None);
        assert_eq!(path_param("/api/org/agents/agent%2D1", "/api/org/agents/", "").as_deref(), Some("agent-1"));
    }
}
