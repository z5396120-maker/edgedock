//! Zero-prompt discovery and sync of Antigravity / Claude / Codex sessions
//! (port of `server/session-sync.mjs`).
//!
//! Behaviour follows the Node module line by line. The one structural change is the parse
//! cache: every transcript / session file is parsed at most once per (mtime, size), and
//! directory listings are reused while the directory's own mtime is unchanged, so an idle
//! tick costs a handful of `stat` calls instead of re-reading megabytes of logs.
//!
//! Extra (non-JS) option keys, all optional and inert when absent:
//! `nowMs` (clock override), `homeDir` (base for the default directories and `~/.local/bin`),
//! `timeoutMs` (`forward_chat_to_claude_session` only).
#![allow(dead_code)]
use crate::store::Store;
use crate::util::{iso_from_ms, now_ms, parse_iso_ms, to_num, truthy, uid, V};
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const MAX_TAIL_BYTES: u64 = 512 * 1024;
/// Messages are shown whole in the session panel (long ones fold there); these only guard
/// against a pasted log filling the saved board.
const MAX_USER_CHARS: usize = 8000;
const MAX_REPLY_CHARS: usize = 24000;
const MAX_HEAD_BYTES: u64 = 8 * 1024;
/// Codex puts its whole base prompt in the first line (`session_meta`), ~30 KB in practice.
const MAX_FIRST_LINE_BYTES: u64 = 1024 * 1024;
/// Session metadata files are a few hundred bytes; anything this large is not one.
const MAX_SESSION_META_BYTES: u64 = 8 * 1024 * 1024;
/// A file (or directory) modified this recently may still change without its mtime moving on
/// filesystems with coarse timestamps, so its cache entry is never trusted.
const RACY_WINDOW: Duration = Duration::from_secs(2);
const CACHE_IDLE_TTL: Duration = Duration::from_secs(600);
const PRUNE_INTERVAL: Duration = Duration::from_secs(30);

const FORWARD_TIMEOUT_MS: u64 = 120_000;
const FORWARD_MAX_BUFFER: usize = 1024 * 1024;
const APPEND_SYSTEM_PROMPT: &str = "若是新功能或新任务且需求尚未完全明确：先用通俗语言复述用户想要的效果，再把不明确的地方挨个追问确认，全部明确后再开始动手；进入执行阶段后只输出最终结论（改动文件、量化验证数据或明确阻塞），严禁输出中间思考、寒暄或过程复述。";

// ───────────────────────────── JS-flavoured string helpers ─────────────────────────────

/// The characters JS `String.prototype.trim` and the regex class `\s` treat as whitespace.
fn is_js_ws(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{000B}' | '\u{000C}' | '\r' | ' ' | '\u{00A0}' | '\u{1680}'
            | '\u{2000}'..='\u{200A}' | '\u{2028}' | '\u{2029}' | '\u{202F}' | '\u{205F}'
            | '\u{3000}' | '\u{FEFF}'
    )
}

/// Regex character class equal to JS `\s`.
const WS: &str = r"[\t\n\x0B\x0C\r \u{00A0}\u{1680}\u{2000}-\u{200A}\u{2028}\u{2029}\u{202F}\u{205F}\u{3000}\u{FEFF}]";

fn js_trim(s: &str) -> &str {
    s.trim_matches(is_js_ws)
}

/// JS `str.length` (UTF-16 code units).
fn u16_len(s: &str) -> usize {
    s.chars().map(char::len_utf16).sum()
}

/// JS `str.slice(0, n)`. A surrogate pair that straddles the cut is dropped whole.
fn u16_prefix(s: &str, n: usize) -> &str {
    let mut units = 0;
    for (i, c) in s.char_indices() {
        let l = c.len_utf16();
        if units + l > n {
            return &s[..i];
        }
        units += l;
    }
    s
}

/// JS `str.slice(-n)`.
fn u16_suffix(s: &str, n: usize) -> &str {
    let mut units = 0;
    let mut start = s.len();
    for (i, c) in s.char_indices().rev() {
        let l = c.len_utf16();
        if units + l > n {
            break;
        }
        units += l;
        start = i;
    }
    &s[start..]
}

/// JS `String(v)` / template-literal conversion of a present JSON value.
fn js_str(v: &Value) -> String {
    match v {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                i.to_string()
            } else if let Some(u) = n.as_u64() {
                u.to_string()
            } else {
                let f = n.as_f64().unwrap_or(f64::NAN);
                if f.is_finite() && f.fract() == 0.0 && f.abs() < 1e21 {
                    format!("{f:.0}")
                } else {
                    n.to_string()
                }
            }
        }
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .map(|it| if it.is_null() { String::new() } else { js_str(it) })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".to_string(),
    }
}

/// Template-literal conversion of a possibly missing property (`undefined`).
fn js_tpl(v: Option<&Value>) -> String {
    match v {
        Some(v) => js_str(v),
        None => "undefined".to_string(),
    }
}

/// `String(a || b || ... || '')`.
fn first_truthy_str(values: &[&Value]) -> String {
    values.iter().find(|v| truthy(v)).map(|v| js_str(v)).unwrap_or_default()
}

fn re(cell: &'static OnceLock<Regex>, pattern: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pattern).expect("static regex"))
}

fn re_tag() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    re(&R, r"<[^>]+>")
}

fn re_quotes() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    re(&R, &format!(r#"^{WS}*["'「『]+|["'」』]+{WS}*$"#))
}

fn re_ws_run() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    re(&R, &format!("{WS}+"))
}

fn re_claude_noise() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    // Text Claude Code itself puts in the user's place: slash-command echoes, reminders, the
    // summary after a compaction, and notices about background tasks and other sessions.
    re(&R, r"^(?i-u:<(command-|system-|local-command|task-notification|side-sessions-event|ci-monitor-event)|This session is being continued from a previous conversation that ran out of context)")
}

fn re_codex_noise() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    re(&R, r"^(?i-u:<(environment_context|instructions|permissions)|# AGENTS\.md instructions)")
}

fn re_user_request() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    re(&R, &format!(r"(?s)(?i-u:<USER_REQUEST>){WS}*(.*?){WS}*(?i-u:</USER_REQUEST>)"))
}

/// Node `path.normalize` (POSIX).
fn node_normalize(p: &str) -> String {
    if p.is_empty() {
        return ".".to_string();
    }
    let absolute = p.starts_with('/');
    let trailing = p.ends_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for seg in p.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if matches!(parts.last(), Some(last) if *last != "..") {
                    parts.pop();
                } else if !absolute {
                    parts.push("..");
                }
            }
            other => parts.push(other),
        }
    }
    let mut out = parts.join("/");
    if out.is_empty() && !absolute {
        out.push('.');
    }
    if !out.is_empty() && trailing && out != "." {
        out.push('/');
    } else if out == "." && trailing {
        out.push('/');
    }
    if absolute {
        format!("/{out}")
    } else {
        out
    }
}

/// Node `path.join(a, b)`.
fn node_join(a: &str, b: &str) -> String {
    if a.is_empty() {
        node_normalize(b)
    } else if b.is_empty() {
        node_normalize(a)
    } else {
        node_normalize(&format!("{a}/{b}"))
    }
}

/// Node `path.basename(p[, ext])`.
fn node_basename(p: &str, ext: Option<&str>) -> String {
    let trimmed = p.trim_end_matches('/');
    let base = trimmed.rsplit('/').next().unwrap_or("");
    if let Some(ext) = ext {
        if base != ext && base.ends_with(ext) {
            return base[..base.len() - ext.len()].to_string();
        }
    }
    base.to_string()
}

/// `serde_json` rejects unpaired `\uD8xx` escapes that `JSON.parse` accepts; replace them
/// with U+FFFD so such a log line is still read. Returns `None` when nothing needed fixing.
fn fix_lone_surrogates(s: &str) -> Option<String> {
    fn hex4(b: &[u8]) -> Option<u32> {
        if b.len() < 4 {
            return None;
        }
        let mut v = 0u32;
        for &c in &b[..4] {
            v = v * 16 + (c as char).to_digit(16)?;
        }
        Some(v)
    }
    fn escape_at(b: &[u8], i: usize) -> Option<u32> {
        if i + 6 <= b.len() && b[i] == b'\\' && b[i + 1] == b'u' {
            hex4(&b[i + 2..i + 6])
        } else {
            None
        }
    }
    let b = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(b.len());
    let mut changed = false;
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'\\' {
            out.push(b[i]);
            i += 1;
            continue;
        }
        match escape_at(b, i) {
            Some(cp) if (0xD800..0xDC00).contains(&cp) => {
                let low = escape_at(b, i + 6).filter(|c| (0xDC00..0xE000).contains(c));
                if low.is_some() {
                    out.extend_from_slice(&b[i..i + 12]);
                    i += 12;
                } else {
                    out.extend_from_slice(b"\\ufffd");
                    changed = true;
                    i += 6;
                }
            }
            Some(cp) if (0xDC00..0xE000).contains(&cp) => {
                out.extend_from_slice(b"\\ufffd");
                changed = true;
                i += 6;
            }
            Some(_) => {
                out.extend_from_slice(&b[i..i + 6]);
                i += 6;
            }
            None => {
                let end = (i + 2).min(b.len());
                out.extend_from_slice(&b[i..end]);
                i = end;
            }
        }
    }
    if !changed {
        return None;
    }
    String::from_utf8(out).ok()
}

/// `JSON.parse` that returns `None` instead of throwing.
fn parse_json(s: &str) -> Option<Value> {
    match serde_json::from_str::<Value>(s) {
        Ok(v) => Some(v),
        Err(_) => {
            if !s.contains("\\u") {
                return None;
            }
            let fixed = fix_lone_surrogates(s)?;
            serde_json::from_str::<Value>(&fixed).ok()
        }
    }
}

/// JS `Date.parse(v || '')`, `NaN` for anything that is not a parseable string.
fn date_parse(v: &Value) -> f64 {
    v.as_str().and_then(parse_iso_ms).map(|ms| ms as f64).unwrap_or(f64::NAN)
}

/// `new Date(ms).toISOString()`; an invalid date (which throws in JS) falls back to `fallback`.
fn iso_from_f64(ms: f64, fallback: &str) -> String {
    if ms.is_finite() && ms.abs() <= 8.64e15 {
        iso_from_ms(ms.trunc() as i64)
    } else {
        fallback.to_string()
    }
}

/// `arr.slice(0, n)` end index for a JS number argument.
fn slice_end(len: usize, n: f64) -> usize {
    if n.is_nan() {
        return 0;
    }
    let n = n.trunc();
    if n < 0.0 {
        let from_end = len as f64 + n;
        if from_end <= 0.0 {
            0
        } else {
            from_end as usize
        }
    } else if n >= len as f64 {
        len
    } else {
        n as usize
    }
}

/// Last `n` items (`arr.slice(-n)`; `slice(-0)` keeps everything, as in JS).
fn tail_slice<T>(items: &[T], n: usize) -> &[T] {
    if n == 0 || n >= items.len() {
        items
    } else {
        &items[items.len() - n..]
    }
}

#[derive(Clone, Copy)]
struct Clock {
    ms: f64,
}

impl Clock {
    fn real() -> Clock {
        Clock { ms: now_ms() as f64 }
    }
    fn from_options(options: &Value) -> Clock {
        match options.opt_n("nowMs") {
            Some(ms) => Clock { ms },
            None => Clock::real(),
        }
    }
    fn iso(&self) -> String {
        iso_from_ms(self.ms as i64)
    }
}

fn mtime_ms_of(meta: &fs::Metadata) -> f64 {
    match meta.modified() {
        Ok(t) => match t.duration_since(UNIX_EPOCH) {
            Ok(d) => d.as_secs() as f64 * 1000.0 + d.subsec_nanos() as f64 / 1e6,
            Err(e) => {
                let d = e.duration();
                -(d.as_secs() as f64 * 1000.0 + d.subsec_nanos() as f64 / 1e6)
            }
        },
        Err(_) => 0.0,
    }
}

// ───────────────────────────────────── caches ─────────────────────────────────────

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn is_racy(mtime: Option<SystemTime>) -> bool {
    match mtime {
        None => true,
        Some(m) => match SystemTime::now().duration_since(m) {
            Ok(age) => age < RACY_WINDOW,
            Err(_) => true,
        },
    }
}

const KIND_CLAUDE_TAIL: u8 = 1;
const KIND_AGY: u8 = 2;
const KIND_CODEX: u8 = 3;
const KIND_CLAUDE_META: u8 = 4;

#[derive(Clone)]
enum Parsed {
    ClaudeTail(Arc<ClaudeTail>),
    Agy(Option<Arc<AgyParsed>>),
    Codex(Option<Arc<CodexParsed>>),
    ClaudeMeta(Option<Arc<ClaudeMeta>>),
}

struct FileSlot {
    mtime: Option<SystemTime>,
    len: u64,
    racy: bool,
    last_used: Instant,
    parses: u64,
    value: Parsed,
}

type FileCache = Mutex<HashMap<(PathBuf, u8), FileSlot>>;

fn file_cache() -> &'static FileCache {
    static C: OnceLock<FileCache> = OnceLock::new();
    C.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Returns the parse of `path`, reusing the cached one while the file's (mtime, size) are
/// unchanged. `None` when the path is not a readable regular file (the entry is evicted).
fn cached_parse(
    path: &Path,
    kind: u8,
    meta: Option<fs::Metadata>,
    parse: impl FnOnce() -> Parsed,
) -> Option<Parsed> {
    let key = (path.to_path_buf(), kind);
    let meta = match meta.or_else(|| fs::metadata(path).ok()) {
        Some(m) if m.is_file() => m,
        _ => {
            lock(file_cache()).remove(&key);
            return None;
        }
    };
    // The signature is taken before reading, so a write that lands during the read leaves the
    // entry looking older than the file and forces a re-parse on the next call.
    let mtime = meta.modified().ok();
    let len = meta.len();
    let racy = is_racy(mtime);
    let mut parses = 0;
    {
        let mut cache = lock(file_cache());
        if let Some(slot) = cache.get_mut(&key) {
            if !slot.racy && !racy && slot.mtime == mtime && slot.len == len {
                slot.last_used = Instant::now();
                return Some(slot.value.clone());
            }
            parses = slot.parses;
        }
    }
    let value = parse();
    lock(file_cache()).insert(
        key,
        FileSlot {
            mtime,
            len,
            racy,
            last_used: Instant::now(),
            parses: parses + 1,
            value: value.clone(),
        },
    );
    Some(value)
}

struct DirSlot {
    mtime: Option<SystemTime>,
    racy: bool,
    last_used: Instant,
    reads: u64,
    dirs: Arc<Vec<String>>,
    files: Arc<Vec<String>>,
}

type DirCache = Mutex<HashMap<(PathBuf, &'static str), DirSlot>>;

fn dir_cache() -> &'static DirCache {
    static C: OnceLock<DirCache> = OnceLock::new();
    C.get_or_init(|| Mutex::new(HashMap::new()))
}

type DirListing = (Arc<Vec<String>>, Arc<Vec<String>>);

/// Sub-directory names and regular-file names ending in `suffix`, both in `readdir` order
/// (symlinks are neither, as with `Dirent.isDirectory()` / `isFile()`). The listing is reused
/// while the directory's mtime is unchanged. `None` when the directory cannot be read.
fn list_dir(dir: &str, suffix: &'static str) -> Option<DirListing> {
    let key = (PathBuf::from(dir), suffix);
    let meta = match fs::metadata(dir) {
        Ok(m) if m.is_dir() => m,
        _ => {
            lock(dir_cache()).remove(&key);
            return None;
        }
    };
    let mtime = meta.modified().ok();
    let racy = is_racy(mtime);
    let mut reads = 0;
    {
        let mut cache = lock(dir_cache());
        if let Some(slot) = cache.get_mut(&key) {
            if !slot.racy && !racy && slot.mtime == mtime {
                slot.last_used = Instant::now();
                return Some((slot.dirs.clone(), slot.files.clone()));
            }
            reads = slot.reads;
        }
    }
    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => {
            lock(dir_cache()).remove(&key);
            return None;
        }
    };
    let mut dirs = Vec::new();
    let mut files = Vec::new();
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else { continue };
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if file_type.is_dir() {
            dirs.push(name.to_string());
        } else if file_type.is_file() && name.ends_with(suffix) {
            files.push(name.to_string());
        }
    }
    let listing = (Arc::new(dirs), Arc::new(files));
    lock(dir_cache()).insert(
        key,
        DirSlot {
            mtime,
            racy,
            last_used: Instant::now(),
            reads: reads + 1,
            dirs: listing.0.clone(),
            files: listing.1.clone(),
        },
    );
    Some(listing)
}

/// Drops cache entries whose file or directory is gone, and entries nobody asked for lately.
/// Runs at most every `PRUNE_INTERVAL` unless forced.
fn prune_caches(force: bool) {
    static LAST: OnceLock<Mutex<Option<Instant>>> = OnceLock::new();
    {
        let mut last = lock(LAST.get_or_init(|| Mutex::new(None)));
        if !force && matches!(*last, Some(t) if t.elapsed() < PRUNE_INTERVAL) {
            return;
        }
        *last = Some(Instant::now());
    }
    let stale_files: Vec<(PathBuf, u8)> = {
        let cache = lock(file_cache());
        cache
            .iter()
            .filter(|(key, slot)| {
                slot.last_used.elapsed() > CACHE_IDLE_TTL
                    || !fs::metadata(&key.0).map(|m| m.is_file()).unwrap_or(false)
            })
            .map(|(key, _)| key.clone())
            .collect()
    };
    if !stale_files.is_empty() {
        let mut cache = lock(file_cache());
        for key in &stale_files {
            cache.remove(key);
        }
        drop(cache);
        let mut slimmed = lock(digests());
        for (path, _) in &stale_files {
            slimmed.remove(path);
        }
    }
    let stale_dirs: Vec<(PathBuf, &'static str)> = {
        let cache = lock(dir_cache());
        cache
            .iter()
            .filter(|(key, slot)| {
                slot.last_used.elapsed() > CACHE_IDLE_TTL
                    || !fs::metadata(&key.0).map(|m| m.is_dir()).unwrap_or(false)
            })
            .map(|(key, _)| key.clone())
            .collect()
    };
    if !stale_dirs.is_empty() {
        let mut cache = lock(dir_cache());
        for key in stale_dirs {
            cache.remove(&key);
        }
    }
}

// ───────────────────────────────────── bounded reads ─────────────────────────────────────

/// Last `max` bytes of a regular file, decoded lossily. Empty on any error.
fn read_tail_text(path: &Path, max: u64) -> String {
    let Ok(mut file) = fs::File::open(path) else { return String::new() };
    let Ok(meta) = file.metadata() else { return String::new() };
    if !meta.is_file() || meta.len() == 0 {
        return String::new();
    }
    let size = meta.len().min(max);
    if file.seek(SeekFrom::Start(meta.len() - size)).is_err() {
        return String::new();
    }
    let mut buf = Vec::with_capacity(size as usize);
    if file.take(size).read_to_end(&mut buf).is_err() {
        return String::new();
    }
    String::from_utf8_lossy(&buf).into_owned()
}

/// How much slimmed conversation is kept per log, and how far back in the file to look for it.
/// One screenshot or pasted page can weigh megabytes, so a plain "last 512 KB" of a busy log may
/// hold nothing of the conversation at all.
const DIGEST_KEEP_BYTES: usize = 2 * 1024 * 1024;
const DIGEST_SCAN_BYTES: [u64; 4] = [1 << 20, 4 << 20, 16 << 20, 64 << 20];

/// The recent lines of a log with the bulky parts taken out, kept up to date by reading only what
/// was appended since the last look.
struct Digest {
    offset: u64,
    /// The bytes just before `offset`: if they changed, the file was rewritten, not appended to.
    mark: Vec<u8>,
    lines: std::collections::VecDeque<String>,
    bytes: usize,
}

type Slimmer = fn(&Value) -> Option<Value>;

fn digests() -> &'static Mutex<HashMap<PathBuf, Digest>> {
    static C: OnceLock<Mutex<HashMap<PathBuf, Digest>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(HashMap::new()))
}

fn read_range(file: &mut fs::File, from: u64, to: u64) -> Option<Vec<u8>> {
    file.seek(SeekFrom::Start(from)).ok()?;
    let mut buf = Vec::with_capacity(to.saturating_sub(from) as usize);
    file.take(to.saturating_sub(from)).read_to_end(&mut buf).ok()?;
    Some(buf)
}

fn slim_line(bytes: &[u8], slim: Slimmer) -> Option<String> {
    let text = String::from_utf8_lossy(bytes);
    let trimmed = js_trim(&text);
    if trimmed.is_empty() {
        return None;
    }
    slim(&parse_json(trimmed)?).map(|v| v.to_string())
}

impl Digest {
    /// Takes in the complete lines of `buf` (which starts at `self.offset`) and returns the
    /// unfinished last one, slimmed, if it already reads as a whole entry.
    fn feed(&mut self, buf: &[u8], slim: Slimmer) -> Option<String> {
        let end = buf.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
        for line in buf[..end].split(|b| *b == b'\n') {
            if let Some(l) = slim_line(line, slim) {
                self.bytes += l.len() + 1;
                self.lines.push_back(l);
            }
        }
        while self.bytes > DIGEST_KEEP_BYTES {
            let Some(l) = self.lines.pop_front() else { break };
            self.bytes -= l.len() + 1;
        }
        self.offset += end as u64;
        if end > 0 {
            self.mark = buf[end.saturating_sub(256)..end].to_vec();
        }
        slim_line(&buf[end..], slim)
    }
}

/// The recent conversation in a log, one slimmed entry per line. Empty on any error.
fn read_digest(path: &Path, slim: Slimmer) -> String {
    let Ok(mut file) = fs::File::open(path) else { return String::new() };
    let Ok(meta) = file.metadata() else { return String::new() };
    if !meta.is_file() || meta.len() == 0 {
        return String::new();
    }
    let len = meta.len();
    let mut cache = lock(digests());
    let known = cache.remove(path).filter(|d| {
        d.offset <= len
            && !d.mark.is_empty()
            && read_range(&mut file, d.offset - d.mark.len() as u64, d.offset).is_some_and(|b| b == d.mark)
    });
    let (digest, rest) = match known {
        Some(mut d) => {
            let Some(buf) = read_range(&mut file, d.offset, len) else { return String::new() };
            let rest = d.feed(&buf, slim);
            (d, rest)
        }
        None => {
            let mut found = None;
            for window in DIGEST_SCAN_BYTES {
                let start = len.saturating_sub(window);
                let Some(mut buf) = read_range(&mut file, start, len) else { return String::new() };
                let mut from = start;
                if start > 0 {
                    // The window opens in the middle of a line.
                    let skip = buf.iter().position(|b| *b == b'\n').map_or(buf.len(), |i| i + 1);
                    buf.drain(..skip);
                    from += skip as u64;
                }
                let mut d = Digest { offset: from, mark: Vec::new(), lines: Default::default(), bytes: 0 };
                let rest = d.feed(&buf, slim);
                let enough = start == 0 || d.bytes * 2 > DIGEST_KEEP_BYTES;
                found = Some((d, rest));
                if enough {
                    break;
                }
            }
            let Some(found) = found else { return String::new() };
            found
        }
    };
    let mut out = String::with_capacity(digest.bytes + rest.as_ref().map_or(0, String::len));
    for l in digest.lines.iter().chain(rest.iter()) {
        out.push_str(l);
        out.push('\n');
    }
    cache.insert(path.to_path_buf(), digest);
    out
}

fn copy_keys(from: &Value, keys: &[&str]) -> Value {
    let mut out = Map::new();
    for k in keys {
        if let Some(v) = from.get(*k).filter(|v| !v.is_null()) {
            out.insert((*k).to_string(), v.clone());
        }
    }
    Value::Object(out)
}

/// A Claude entry without tool output, reasoning and picture data. Entries that are not part of
/// the conversation keep only their place in the thread (needed to tell which branch is live).
fn slim_claude_entry(entry: &Value) -> Option<Value> {
    const LINKS: [&str; 5] = ["type", "uuid", "parentUuid", "logicalParentUuid", "isSidechain"];
    // Copies of what was sent to the model, not part of the conversation.
    if entry.at("type").as_str() == Some("api-request-blob") {
        return None;
    }
    let mut out = copy_keys(entry, &LINKS);
    if queued_human_prompt(entry).is_some() {
        out.set("attachment", entry.at("attachment").clone());
        out.set("timestamp", entry.at("timestamp").clone());
        return Some(out);
    }
    let msg = entry.at("message");
    if !msg.is_object() {
        return entry.t("uuid").then_some(out);
    }
    for k in ["timestamp", "isMeta", "cwd"] {
        if let Some(v) = entry.get(k) {
            out.set(k, v.clone());
        }
    }
    let tool_result = entry.at("toolUseResult");
    if truthy(tool_result) {
        let answers = tool_result.at("answers");
        out.set("toolUseResult", if answers.is_object() { json!({ "answers": answers.clone() }) } else { json!(true) });
    }
    let mut slim_msg = copy_keys(msg, &["role", "id", "model"]);
    let content = match msg.at("content") {
        Value::Array(blocks) => Value::Array(
            blocks
                .iter()
                .filter_map(|b| match b.at("type").as_str() {
                    Some("thinking" | "redacted_thinking") => None,
                    Some("tool_result") => Some(copy_keys(b, &["type", "tool_use_id"])),
                    Some("image") => {
                        let src = b.at("source");
                        if msg.at("role").as_str() != Some("user") || truthy(tool_result) || src.s("type") != "base64" {
                            return None;
                        }
                        let path = save_log_image(src.s("data"), src.s("media_type"))?;
                        Some(json!({ "type": "image", "source": { "type": "saved", "path": path } }))
                    }
                    Some("tool_use") => {
                        let mut b = b.clone();
                        // Whole files written by a tool; plans, questions and recaps nest or stay short.
                        if let Some(input) = b.get_mut("input").and_then(Value::as_object_mut) {
                            for (key, v) in input.iter_mut() {
                                let long = v.as_str().filter(|t| t.len() > 4096 && key != "actions" && key != "recap");
                                if let Some(cut) = long.map(|t| u16_prefix(t, 200).to_string()) {
                                    *v = cut.into();
                                }
                            }
                        }
                        Some(b)
                    }
                    _ => Some(b.clone()),
                })
                .collect(),
        ),
        other => other.clone(),
    };
    slim_msg.set("content", content);
    out.set("message", slim_msg);
    Some(out)
}

/// A Codex entry without tool output, reasoning and picture data.
fn slim_codex_entry(entry: &Value) -> Option<Value> {
    if !entry.is_object() {
        return None;
    }
    let mut out = copy_keys(entry, &["timestamp", "type", "ordinal"]);
    let p = entry.at("payload");
    let payload = match (entry.at("type").as_str(), p.at("type").as_str()) {
        (Some("response_item"), Some("custom_tool_call")) => {
            let mut out = copy_keys(p, &["type", "name"]);
            out.set("input", u16_prefix(p.s("input"), 400));
            out
        }
        (Some("response_item"), Some("message")) => {
            let mut p = copy_keys(p, &["type", "role", "phase", "content"]);
            if let Some(blocks) = p.get_mut("content").and_then(Value::as_array_mut) {
                for c in blocks.iter_mut() {
                    let saved = c
                        .s("image_url")
                        .strip_prefix("data:")
                        .and_then(|u| u.split_once(";base64,"))
                        .map(|(head, data)| save_log_image(data, head).unwrap_or_default());
                    if let Some(path) = saved {
                        c.set("image_url", path);
                    }
                }
            }
            p
        }
        (Some("response_item"), Some("function_call"))
            if matches!(p.at("name").as_str(), Some("update_plan" | "request_user_input" | "request_user_input_async")) =>
        {
            p.clone()
        }
        (Some("response_item"), Some("function_call")) => {
            let mut out = copy_keys(p, &["type", "name"]);
            if p.s("arguments").len() <= 4096 {
                out.set("arguments", p.at("arguments").clone());
            }
            out
        }
        _ => copy_keys(p, &["type", "model"]),
    };
    out.set("payload", payload);
    Some(out)
}

/// First `max` bytes of a regular file, decoded lossily. Empty on any error.
fn read_head_text(path: &Path, max: u64) -> String {
    let Ok(file) = fs::File::open(path) else { return String::new() };
    let Ok(meta) = file.metadata() else { return String::new() };
    if !meta.is_file() || meta.len() == 0 {
        return String::new();
    }
    let size = meta.len().min(max);
    let mut buf = Vec::with_capacity(size as usize);
    if file.take(size).read_to_end(&mut buf).is_err() {
        return String::new();
    }
    String::from_utf8_lossy(&buf).into_owned()
}

/// The first line of a regular file (without the newline), reading at most `max` bytes.
/// Empty on any error or when the line is longer than `max`.
fn read_first_line(path: &Path, max: u64) -> String {
    use std::io::BufRead;
    let Ok(file) = fs::File::open(path) else { return String::new() };
    let Ok(meta) = file.metadata() else { return String::new() };
    if !meta.is_file() || meta.len() == 0 {
        return String::new();
    }
    let mut buf = Vec::new();
    let mut reader = std::io::BufReader::new(file.take(max));
    if reader.read_until(b'\n', &mut buf).is_err() {
        return String::new();
    }
    if buf.last() == Some(&b'\n') {
        buf.pop();
    } else if buf.len() as u64 >= max && meta.len() > max {
        return String::new();
    }
    String::from_utf8_lossy(&buf).into_owned()
}

// ───────────────────────────────────── shared pieces ─────────────────────────────────────

pub fn is_ephemeral_temp_path(cwd: &str) -> bool {
    if cwd.is_empty() {
        return false;
    }
    let lower = cwd.to_ascii_lowercase();
    lower.starts_with("/var/folders/")
        || lower.starts_with("/private/var/folders/")
        || lower.starts_with("/tmp/")
        || lower.starts_with("/private/tmp/")
        || lower.contains("/scratch-workspaces/")
}

fn clean_short_title(raw: &str, fallback: &str, max_len: usize) -> String {
    let s = re_tag().replace_all(raw, " ");
    let s = re_quotes().replace_all(&s, "");
    let s = re_ws_run().replace_all(&s, " ");
    let s = js_trim(&s);
    if s.is_empty() {
        return fallback.to_string();
    }
    if u16_len(s) > max_len {
        format!("{}…", u16_prefix(s, max_len.saturating_sub(1)))
    } else {
        s.to_string()
    }
}

/// The task in a prompt another agent sent: a message from the bus carries a header naming who
/// sent it, which would otherwise be all a short title shows. `asker` is for a session whose
/// prompt does not say who started it.
fn asked_title(prompt: &str, asker: Option<&str>) -> String {
    let (from, task) = match prompt.strip_prefix("[EdgeDock Bus from @").and_then(|r| r.split_once(']')) {
        Some((head, rest)) => {
            let from = match head.split(' ').next().unwrap_or("") {
                "claude" => "Claude",
                "codex" => "Codex",
                "gemini" => "Antigravity",
                other => other,
            };
            (Some(from), rest.split_once("\n\n").map_or(rest, |(_, task)| task))
        }
        None => (asker, prompt),
    };
    match from.filter(|f| !f.is_empty()) {
        Some(from) => crate::trf!("{from} 请来：{}", "For {from}: {}", js_trim(task)),
        None => task.to_string(),
    }
}

fn map_step_status(raw: &str) -> &'static str {
    match raw.to_lowercase().as_str() {
        "done" | "completed" | "skipped" => "done",
        "in_progress" | "running" | "active" => "running",
        "failed" | "blocked" | "needs_input" => "blocked",
        _ => "pending",
    }
}

/// `update_plan` without a new list: `{advance:true}` finishes the step in progress and starts
/// the next one; `{done:[n], start:m}` names steps by their 1-based place.
/// The link that brings a session back up in the app it runs in, or `None` when that app has
/// no such link. Codex threads open by id. A Claude session started in the desktop app opens
/// its own window; one started in a terminal is pulled into the desktop app by the same id.
pub fn native_open_url(session_id: &str) -> Option<String> {
    let is_id = |s: &str| !s.is_empty() && s.len() <= 64 && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    if let Some(id) = session_id.strip_prefix("codex-") {
        return is_id(id).then(|| format!("codex://threads/{id}"));
    }
    if session_id.starts_with("agy-") || !is_id(session_id) {
        return None;
    }
    let root = crate::util::home_dir().join("Library/Application Support/Claude/claude-code-sessions");
    let desktop_id = fs::read_dir(&root).ok().and_then(|accounts| {
        accounts.flatten().find_map(|account| {
            fs::read_dir(account.path()).ok()?.flatten().find_map(|space| {
                fs::read_dir(space.path()).ok()?.flatten().find_map(|file| {
                    let name = file.file_name().to_string_lossy().to_string();
                    if !name.starts_with("local_") || !name.ends_with(".json") {
                        return None;
                    }
                    let v: Value = serde_json::from_str(&fs::read_to_string(file.path()).ok()?).ok()?;
                    (v.at("cliSessionId").as_str() == Some(session_id))
                        .then(|| v.s("sessionId").to_string())
                        .filter(|id| id.strip_prefix("local_").is_some_and(is_id))
                })
            })
        })
    });
    Some(match desktop_id {
        Some(local) => format!("claude://code/continue?session={local}"),
        None => format!("claude://resume?session={session_id}"),
    })
}

/// Keeps what the user said and, of the replies in each round, only the last one: the
/// remarks made while working ("now running the tests") are not conclusions.
fn final_replies_only(items: Vec<Msg>) -> Vec<Msg> {
    let mut out: Vec<Msg> = Vec::with_capacity(items.len());
    for m in items {
        if m.role != "user" && out.last().is_some_and(|prev| prev.role != "user") {
            out.pop();
        }
        out.push(m);
    }
    out
}

fn apply_plan_moves(steps: &mut [Step], input: &Value) {
    if steps.is_empty() {
        return;
    }
    if input.at("advance").as_bool() == Some(true) {
        let current = steps.iter().position(|s| s.status == "running");
        if let Some(i) = current {
            steps[i].status = "done";
        }
        let from = current.map(|i| i + 1).unwrap_or(0);
        if let Some(next) = steps.iter().skip(from).position(|s| s.status == "pending") {
            steps[from + next].status = "running";
        }
    }
    for n in input.arr("done") {
        if let Some(i) = n.as_u64().and_then(|n| (n as usize).checked_sub(1)) {
            if let Some(step) = steps.get_mut(i) {
                step.status = "done";
            }
        }
    }
    if let Some(i) = input.at("start").as_u64().and_then(|n| (n as usize).checked_sub(1)) {
        if i < steps.len() {
            for step in steps.iter_mut().filter(|s| s.status == "running") {
                step.status = "pending";
            }
            steps[i].status = "running";
        }
    }
}

fn map_step_status_value(v: &Value) -> &'static str {
    if truthy(v) {
        map_step_status(&js_str(v))
    } else {
        "pending"
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Step {
    title: String,
    status: &'static str,
}

fn steps_value(steps: &[Step]) -> Value {
    Value::Array(steps.iter().map(|s| json!({ "title": s.title, "status": s.status })).collect())
}

/// `list.map(it => ({ title: clean(it?.[a] || it?.[b]), status: map(it?.status) }))`.
fn steps_from_items(items: &[Value], primary: &str, secondary: &str) -> Vec<Step> {
    items
        .iter()
        .map(|it| Step {
            title: clean_short_title(
                &first_truthy_str(&[it.at(primary), it.at(secondary)]),
                crate::util::tr("执行步骤", "Step"),
                42,
            ),
            status: map_step_status_value(it.at("status")),
        })
        .filter(|s| !s.title.is_empty())
        .collect()
}

/// A chat message lifted from a transcript. `timestamp == None` means the entry had none and
/// "now" is filled in when the message is handed out (as the JS does on every parse).
#[derive(Clone, Debug)]
struct Msg {
    external_id: String,
    role: &'static str,
    kind: Option<&'static str>,
    content: String,
    timestamp: Option<Value>,
}

impl Msg {
    fn timestamp_value(&self, clock: &Clock) -> Value {
        self.timestamp.clone().unwrap_or_else(|| Value::String(clock.iso()))
    }
    fn to_value(&self, clock: &Clock) -> Value {
        let mut m = Map::new();
        m.insert("externalId".into(), Value::String(self.external_id.clone()));
        m.insert("role".into(), Value::String(self.role.to_string()));
        if let Some(kind) = self.kind {
            m.insert("kind".into(), Value::String(kind.to_string()));
        }
        m.insert("content".into(), Value::String(self.content.clone()));
        m.insert("timestamp".into(), self.timestamp_value(clock));
        Value::Object(m)
    }
}

fn msgs_value(msgs: &[Msg], clock: &Clock) -> Value {
    Value::Array(msgs.iter().map(|m| m.to_value(clock)).collect())
}

fn truthy_clone(v: &Value) -> Option<Value> {
    if truthy(v) {
        Some(v.clone())
    } else {
        None
    }
}

/// Text of the `{type:'text', text:string}` blocks, each trimmed, empties dropped.
fn text_blocks(content: &Value, sep: &str) -> String {
    content
        .as_array()
        .map(|blocks| {
            blocks
                .iter()
                .filter(|b| b.at("type").as_str() == Some("text"))
                .filter_map(|b| b.at("text").as_str())
                .map(js_trim)
                .filter(|t| !t.is_empty())
                .collect::<Vec<_>>()
                .join(sep)
        })
        .unwrap_or_default()
}

// ───────────────────────────────────── Claude transcripts ─────────────────────────────────────

#[derive(Default)]
struct PlanInfo {
    steps: Vec<Step>,
    model: Option<String>,
    last_user_prompt: String,
}

#[derive(Default)]
struct ClaudeTail {
    /// Every conclusion message found in the tail (callers take the last N).
    conclusions: Vec<Msg>,
    plan: PlanInfo,
    /// The multiple-choice question the session is waiting on (`AskUserQuestion`), or Null.
    question: Value,
    /// The desktop app's "next step" box for the last turn (recap, question, buttons), or Null.
    next_step: Value,
    /// Files it sent you and pictures you sent it, newest last.
    files: Vec<Value>,
    /// What it is doing right now (its latest tool call), `{ text, at }`, or Null once it has
    /// answered.
    activity: Value,
    /// Ids of messages on a branch you went back from (edited or rewound): the Claude window no
    /// longer shows them.
    rewound: Vec<String>,
}

/// Something you typed (not a tool result or a note Claude Code added).
fn is_typed_prompt(entry: &Value) -> bool {
    let msg = entry.at("message");
    msg.at("role").as_str() == Some("user")
        && !entry.t("toolUseResult")
        && entry.at("isMeta").as_bool() != Some(true)
        && !msg.at("content").as_array().is_some_and(|b| b.iter().any(|b| b.at("type").as_str() == Some("tool_result")))
}

/// Indexes of the entries on abandoned branches: a prompt that left the live thread, and
/// everything after it. Parallel tool results also sit beside the thread, so only prompts count.
fn rewound_entries(entries: &[Value]) -> HashSet<usize> {
    let linked = |e: &Value| e.t("uuid") && e.at("isSidechain").as_bool() != Some(true);
    let by_id: HashMap<&str, &Value> = entries.iter().filter(|e| linked(e)).map(|e| (e.s("uuid"), e)).collect();
    let mut live: HashSet<&str> = HashSet::new();
    let mut at = entries.iter().rev().find(|e| linked(e));
    while let Some(e) = at {
        if !live.insert(e.s("uuid")) {
            break;
        }
        let parent = e.opt_s("parentUuid").or_else(|| e.opt_s("logicalParentUuid")).unwrap_or("");
        at = by_id.get(parent).copied();
    }
    let mut gone: HashSet<&str> = HashSet::new();
    let mut out = HashSet::new();
    for (i, e) in entries.iter().enumerate().filter(|(_, e)| linked(e)) {
        let (id, parent) = (e.s("uuid"), e.s("parentUuid"));
        if live.contains(id) {
            continue;
        }
        if gone.contains(parent) || (live.contains(parent) && is_typed_prompt(e)) {
            gone.insert(id);
            out.insert(i);
        }
    }
    out
}

/// Claude's computer-use access requests, which wait on a confirmation inside the Claude app.
fn asks_for_computer_control(name: &str) -> bool {
    name.contains("computer-use__") && (name.ends_with("__request_access") || name.ends_with("__request_full_control"))
}

/// "运行：跑测试" / "读取 App.tsx": a tool call in a few words, or None for bookkeeping calls
/// the user does not need to see.
fn describe_tool_call(name: &str, input: &Value) -> Option<String> {
    let base = |p: &str| p.rsplit('/').next().unwrap_or(p).to_string();
    let short = |t: &str| u16_prefix(js_trim(t.lines().next().unwrap_or("")), 60).to_string();
    let text = match name {
        "Bash" => crate::trf!("运行：{}", "Running: {}", short(input.opt_s("description").unwrap_or_else(|| input.s("command")))),
        "Read" => crate::trf!("读取 {}", "Reading {}", base(input.s("file_path"))),
        "Edit" | "MultiEdit" => crate::trf!("修改 {}", "Editing {}", base(input.s("file_path"))),
        "Write" => crate::trf!("写入 {}", "Writing {}", base(input.s("file_path"))),
        "NotebookEdit" => crate::trf!("修改 {}", "Editing {}", base(input.s("notebook_path"))),
        "Grep" | "Glob" => crate::trf!("搜索 {}", "Searching {}", short(input.s("pattern"))),
        "WebSearch" => crate::trf!("搜索网页：{}", "Searching the web: {}", short(input.s("query"))),
        "WebFetch" => crate::util::tr("读取网页", "Reading a web page").to_string(),
        "Agent" | "Task" => crate::trf!("派子代理：{}", "Sub-agent: {}", short(input.s("description"))),
        "AskUserQuestion" => crate::util::tr("等你回答问题", "Waiting for your answer").to_string(),
        "ToolSearch" | "TodoWrite" | "TaskCreate" | "TaskUpdate" | "TaskList" | "TaskGet" => return None,
        n if n.contains("ccd_turn__") || n.contains("edgedock__") || n.contains("vibeplan__") || n.contains("ccd_session__mark_chapter") => return None,
        n if asks_for_computer_control(n) => crate::util::tr("等你在 Claude 里确认电脑控制", "Waiting for you to allow computer control in Claude").to_string(),
        n if n.contains("computer-use__") => crate::util::tr("操作电脑上的 App", "Using an app on this Mac").to_string(),
        n if n.contains("Browser__") || n.contains("claude-in-chrome__") => crate::util::tr("操作浏览器", "Using the browser").to_string(),
        n if n.starts_with("mcp__") => crate::trf!("调用 {}", "Calling {}", n.rsplit("__").next().unwrap_or(n)),
        n => crate::trf!("调用 {n}", "Calling {n}"),
    };
    Some(text)
}

/// A Codex tool call in a few words, or None for bookkeeping calls.
fn describe_codex_call(p: &Value) -> Option<String> {
    static CMD: OnceLock<Regex> = OnceLock::new();
    let short = |t: &str| u16_prefix(js_trim(t.lines().next().unwrap_or("")), 60).to_string();
    let run = |t: &str| crate::trf!("运行：{}", "Running: {}", short(t));
    let name = p.s("name");
    if p.s("type") == "custom_tool_call" {
        let input = p.s("input");
        if name == "apply_patch" || input.contains("tools.apply_patch") {
            return Some(crate::util::tr("修改文件", "Editing files").to_string());
        }
        let cmd = re(&CMD, r#"(?s)\bcmd\s*:\s*["'`](.+?)(?:["'`]\s*[,}]|$)"#).captures(input).map(|c| c[1].replace("\\n", "\n"));
        return Some(match cmd {
            Some(c) => run(&c),
            None => crate::util::tr("运行一段脚本", "Running a script").to_string(),
        });
    }
    let args = parse_json(p.s("arguments")).unwrap_or(Value::Null);
    match name {
        "wait" | "update_plan" | "write_stdin" => None,
        "request_user_input" | "request_user_input_async" => Some(crate::util::tr("等你回答问题", "Waiting for your answer").to_string()),
        _ => Some(
            [args.opt_s("cmd"), args.opt_s("command")]
                .into_iter()
                .flatten()
                .find(|c| !c.is_empty())
                .map(run)
                .or_else(|| args.opt_s("title").filter(|t| !t.is_empty()).map(short))
                .unwrap_or_else(|| crate::trf!("调用 {name}", "Calling {name}")),
        ),
    }
}

/// An Antigravity tool call in a few words, or None for bookkeeping calls.
fn describe_agy_call(name: &str, args: &Value) -> Option<String> {
    let arg = |k: &str| args.s(k).trim_matches('"').to_string();
    let base = |k: &str| arg(k).rsplit('/').next().unwrap_or("").to_string();
    let short = |t: String| u16_prefix(js_trim(t.lines().next().unwrap_or("")), 60).to_string();
    Some(match name {
        "run_command" => {
            let what = arg("toolSummary");
            crate::trf!("运行：{}", "Running: {}", short(if what.is_empty() { arg("CommandLine") } else { what }))
        }
        "read_file" => crate::trf!("读取 {}", "Reading {}", base("Path")),
        "edit_file" => crate::trf!("修改 {}", "Editing {}", base("Path")),
        "write_file" => crate::trf!("写入 {}", "Writing {}", base("Path")),
        "search_web" => crate::trf!("搜索网页：{}", "Searching the web: {}", short(arg("query"))),
        "invoke_subagent" => crate::trf!("派子代理：{}", "Sub-agent: {}", short(arg("Role"))),
        "ask_question" => crate::util::tr("等你回答问题", "Waiting for your answer").to_string(),
        "" | "update_focus" | "update_steps" | "manage_task" => return None,
        n => crate::trf!("调用 {n}", "Calling {n}"),
    })
}

/// A message another session sent through EdgeDock; it says nothing about what this one is for.
fn is_relayed(text: &str) -> bool {
    text.starts_with("[EdgeDock")
}

/// A file or picture shown in a conversation: `{ path, name, image, from, at, caption? }`.
fn file_entry(path: &str, from: &str, at: &Value, caption: Option<&str>) -> Value {
    let name = node_basename(path, None);
    let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    let image = matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "gif" | "webp");
    let mut v = json!({ "path": path, "name": name, "image": image, "from": from, "at": at.clone() });
    if let Some(c) = caption.filter(|c| !c.is_empty()) {
        v.set("caption", u16_prefix(c, 160));
    }
    v
}

/// Saves a picture that lives only inside a log (base64) as a file, once, and returns its path.
fn save_log_image(data_b64: &str, media_type: &str) -> Option<String> {
    use std::hash::{Hash, Hasher};
    if data_b64.len() < 64 {
        return None;
    }
    let mut h = std::collections::hash_map::DefaultHasher::new();
    data_b64.hash(&mut h);
    let ext = match media_type {
        "image/jpeg" | "image/jpg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        _ => "png",
    };
    let dir = crate::util::home_dir().join(".edgedock").join("cache").join("images");
    let path = dir.join(format!("{:016x}.{ext}", h.finish()));
    if !path.exists() {
        let bytes = decode_base64(data_b64.trim())?;
        fs::create_dir_all(&dir).ok()?;
        fs::write(&path, bytes).ok()?;
    }
    Some(path.to_string_lossy().into_owned())
}

/// Standard base64 (with or without padding) → bytes.
fn decode_base64(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in text.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' | b'\n' | b'\r' => continue,
            _ => return None,
        } as u32;
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

/// Drops files older than the messages shown beside them.
fn recent_files(mut files: Vec<Value>, messages: &[Msg]) -> Vec<Value> {
    let oldest = tail_slice(messages, 12).first().and_then(|m| m.timestamp.as_ref()).map(date_parse);
    if let Some(oldest) = oldest.filter(|t| !t.is_nan()) {
        files.retain(|f| !(date_parse(f.at("at")) < oldest));
    }
    newest_files(files, 8)
}

/// Keeps the newest few, newest last, without repeats.
fn newest_files(mut files: Vec<Value>, keep: usize) -> Vec<Value> {
    let mut seen = HashSet::new();
    files.reverse();
    files.retain(|f| seen.insert(f.s("path").to_string()));
    files.truncate(keep);
    files.reverse();
    files
}

/// Text of a message the user typed mid-turn (Claude Code queues it as an attachment).
fn queued_human_prompt(entry: &Value) -> Option<String> {
    if entry.at("type").as_str() != Some("attachment") {
        return None;
    }
    let att = entry.at("attachment");
    if att.at("type").as_str() != Some("queued_command") || att.at("isMeta").as_bool() == Some(true) {
        return None;
    }
    let human = att.at("origin").at("kind").as_str() == Some("human") || att.at("humanTurn").as_bool() == Some(true);
    let mode = att.at("commandMode").as_str();
    if !human || !(mode.is_none() || mode == Some("prompt")) {
        return None;
    }
    let text = js_trim(att.at("prompt").as_str().unwrap_or("")).to_string();
    (!text.is_empty() && !re_claude_noise().is_match(&text)).then_some(text)
}

fn parse_claude_tail(raw: &str) -> ClaudeTail {
    let mut items: Vec<Msg> = Vec::new();
    let mut assistant_idx: HashMap<String, usize> = HashMap::new();

    let mut steps: Vec<Step> = Vec::new();
    let mut model: Option<String> = None;
    let mut last_user_prompt = String::new();
    let mut task_map: Vec<(String, Step)> = Vec::new();
    let mut question = Value::Null;
    let mut next_step = Value::Null;
    let mut activity = Value::Null;
    let mut files: Vec<Value> = Vec::new();

    let mut rewound: Vec<String> = Vec::new();

    let entries: Vec<Value> = raw
        .split('\n')
        .map(js_trim)
        .filter(|l| !l.is_empty())
        .filter_map(parse_json)
        // Copies of what was sent to the model, not part of the conversation.
        .filter(|e| e.at("type").as_str() != Some("api-request-blob"))
        .collect();
    let abandoned = rewound_entries(&entries);

    for (idx, entry) in entries.into_iter().enumerate() {
        if abandoned.contains(&idx) {
            let msg = entry.at("message");
            match msg.at("role").as_str() {
                Some("user") => rewound.push(format!("claude-u:{}", entry.s("uuid"))),
                Some("assistant") if msg.t("id") => rewound.push(format!("claude-a:{}", js_str(msg.at("id")))),
                _ => {}
            }
            continue;
        }
        // A message the user typed while Claude was still working is stored as a queued
        // command, not as a user message; peer messages and notifications queue the same way.
        if let Some(text) = queued_human_prompt(&entry) {
            let id = [entry.at("attachment").at("source_uuid"), entry.at("uuid")]
                .into_iter()
                .find(|v| truthy(v))
                .map(js_str)
                .unwrap_or_else(|| idx.to_string());
            items.push(Msg {
                external_id: format!("claude-u:{id}"),
                role: "user",
                kind: None,
                content: u16_prefix(&text, MAX_USER_CHARS).to_string(),
                timestamp: truthy_clone(entry.at("timestamp")),
            });
            last_user_prompt = text;
            continue;
        }
        let msg = entry.at("message");
        if !msg.is_object() {
            continue;
        }
        let role = msg.at("role");

        // ── conclusion messages ──
        if truthy(role) {
            let ts = truthy_clone(entry.at("timestamp"));
            let uuid_or_idx = || {
                let uuid = entry.at("uuid");
                if truthy(uuid) {
                    js_str(uuid)
                } else {
                    idx.to_string()
                }
            };
            // Tool results come back as "user" entries, sometimes with a short note
            // ("Tool loaded.") beside them; neither is something the user said.
            let is_tool_echo = entry.t("toolUseResult")
                || entry.at("isMeta").as_bool() == Some(true)
                || msg.at("content").as_array().is_some_and(|blocks| {
                    blocks.iter().any(|b| b.at("type").as_str() == Some("tool_result"))
                });
            // What you picked in a question box is your side of the conversation too.
            let picked: Vec<String> = entry
                .at("toolUseResult")
                .at("answers")
                .as_object()
                .map(|a| a.iter().filter_map(|(q, v)| Some(format!("{q}\n→ {}", v.as_str()?))).collect())
                .unwrap_or_default();
            if !picked.is_empty() {
                items.push(Msg {
                    external_id: format!("claude-u:{}", uuid_or_idx()),
                    role: "user",
                    kind: None,
                    content: u16_prefix(&picked.join("\n"), MAX_USER_CHARS).to_string(),
                    timestamp: ts,
                });
            } else if role.as_str() == Some("user") && !is_tool_echo {
                let content = msg.at("content");
                let text = match content {
                    Value::String(s) => js_trim(s).to_string(),
                    Value::Array(_) => text_blocks(content, "\n"),
                    _ => String::new(),
                };
                if !text.is_empty() && !re_claude_noise().is_match(&text) {
                    items.push(Msg {
                        external_id: format!("claude-u:{}", uuid_or_idx()),
                        role: "user",
                        kind: None,
                        content: u16_prefix(&text, MAX_USER_CHARS).to_string(),
                        timestamp: ts,
                    });
                }
            } else if role.as_str() == Some("assistant") {
                let content = msg.at("content");
                let has_tool_use = content
                    .as_array()
                    .map(|blocks| blocks.iter().any(|b| b.at("type").as_str() == Some("tool_use")))
                    .unwrap_or(false);
                if !has_tool_use {
                    let text = text_blocks(content, "\n");
                    if !text.is_empty() {
                        let id = msg.at("id");
                        let key = if truthy(id) { js_str(id) } else { uuid_or_idx() };
                        let ext_id = format!("claude-a:{key}");
                        match assistant_idx.get(&ext_id) {
                            None => {
                                assistant_idx.insert(ext_id.clone(), items.len());
                                items.push(Msg {
                                    external_id: ext_id,
                                    role: "master",
                                    kind: Some("brief"),
                                    content: u16_prefix(&text, MAX_REPLY_CHARS).to_string(),
                                    timestamp: ts,
                                });
                            }
                            Some(&at) => {
                                let existing = &mut items[at];
                                if u16_len(&text) >= u16_len(&existing.content) {
                                    existing.content = u16_prefix(&text, MAX_REPLY_CHARS).to_string();
                                    existing.timestamp = ts;
                                }
                            }
                        }
                    }
                }
            }
        }

        // ── files it sent you, pictures you sent it ──
        if let Some(blocks) = msg.at("content").as_array() {
            for b in blocks {
                match b.at("type").as_str() {
                    Some("tool_use") if b.at("name").as_str() == Some("SendUserFile") => {
                        let cwd = entry.opt_s("cwd").unwrap_or("");
                        for f in b.at("input").arr("files") {
                            let Some(p) = f.as_str().filter(|p| !p.is_empty()) else { continue };
                            let full = if p.starts_with('/') || cwd.is_empty() { p.to_string() } else { node_join(cwd, p) };
                            files.push(file_entry(&full, "agent", entry.at("timestamp"), b.at("input").opt_s("caption")));
                        }
                    }
                    Some("image") if role.as_str() == Some("user") && !entry.t("toolUseResult") => {
                        let src = b.at("source");
                        if src.s("type") == "saved" {
                            files.push(file_entry(src.s("path"), "user", entry.at("timestamp"), None));
                        } else if src.s("type") == "base64" {
                            if let Some(p) = save_log_image(src.s("data"), src.s("media_type")) {
                                files.push(file_entry(&p, "user", entry.at("timestamp"), None));
                            }
                        }
                    }
                    _ => {}
                }
            }
        }

        // ── what it is doing right now ──
        if role.as_str() == Some("assistant") {
            if let Some(blocks) = msg.at("content").as_array() {
                let mut called = false;
                for b in blocks.iter().filter(|b| b.at("type").as_str() == Some("tool_use")) {
                    called = true;
                    if let Some(text) = describe_tool_call(b.s("name"), b.at("input")) {
                        activity = json!({ "text": text, "at": entry.at("timestamp").clone() });
                        // Asking for control of the Mac: the Claude app shows its own confirmation,
                        // which only you can answer there.
                        if asks_for_computer_control(b.s("name")) {
                            activity.set("confirmInApp", true);
                        }
                    }
                }
                // A reply with no tool call ends the turn.
                if !called && blocks.iter().any(|b| b.at("type").as_str() == Some("text")) {
                    activity = Value::Null;
                }
            }
        }

        // ── a question waiting for an answer ──
        if let Some(blocks) = msg.at("content").as_array() {
            for b in blocks {
                // It started working again (your reply reached it some other way): the box is done.
                if b.at("type").as_str() == Some("tool_use") && next_step.is_object() && b.at("id") != next_step.at("id") {
                    next_step = Value::Null;
                }
                match b.at("type").as_str() {
                    Some("tool_use") if b.at("name").as_str().is_some_and(|n| n.ends_with("ccd_turn__wrap_up")) => {
                        let input = b.at("input");
                        let actions = match input.at("actions") {
                            Value::String(s) => parse_json(s).unwrap_or(Value::Null),
                            other => other.clone(),
                        };
                        if input.t("recap") {
                            next_step = json!({
                                "id": b.at("id").clone(),
                                "at": entry.at("timestamp").clone(),
                                "recap": input.at("recap").clone(),
                                "ask": input.at("ask").clone(),
                                "actions": if actions.is_array() { actions } else { json!([]) },
                            });
                        }
                    }
                    Some("tool_use") if b.at("name").as_str() == Some("AskUserQuestion") => {
                        let questions = b.at("input").at("questions");
                        if questions.as_array().is_some_and(|q| !q.is_empty()) {
                            question = json!({
                                "toolUseId": b.at("id").clone(),
                                "askedAt": entry.at("timestamp").clone(),
                                "questions": questions.clone(),
                            });
                        }
                    }
                    Some("tool_result")
                        if question.is_object() && b.at("tool_use_id") == question.at("toolUseId") =>
                    {
                        question = Value::Null;
                    }
                    _ => {}
                }
            }
        }
        // Anything the user typed after the question also settles it.
        if question.is_object() && role.as_str() == Some("user") {
            let typed = match msg.at("content") {
                Value::String(s) => !js_trim(s).is_empty(),
                c => c.as_array().is_some_and(|bl| bl.iter().any(|b| b.at("type").as_str() == Some("text"))),
            };
            if typed && !entry.t("toolUseResult") && entry.at("isMeta").as_bool() != Some(true) {
                question = Value::Null;
            }
        }
        // A new message from you starts the next turn: the last turn's box is done with.
        if next_step.is_object() && role.as_str() == Some("user") && entry.at("isMeta").as_bool() != Some(true) {
            let typed = match msg.at("content") {
                Value::String(s) => !js_trim(s).is_empty(),
                c => c.as_array().is_some_and(|bl| bl.iter().any(|b| b.at("type").as_str() == Some("text"))),
            };
            if typed && !entry.t("toolUseResult") {
                next_step = Value::Null;
            }
        }

        // ── plan / model / last prompt ──
        if let Some(m) = msg.at("model").as_str().filter(|m| !m.is_empty()) {
            model = Some(m.to_string());
        }
        if role.as_str() == Some("user") {
            let content = msg.at("content");
            let text = match content {
                Value::String(s) => js_trim(s).to_string(),
                Value::Array(_) => text_blocks(content, " "),
                _ => String::new(),
            };
            if !text.is_empty() && !re_claude_noise().is_match(&text) {
                last_user_prompt = text;
            }
            continue;
        }
        let Some(blocks) = msg.at("content").as_array() else { continue };
        for b in blocks {
            if b.at("type").as_str() != Some("tool_use") {
                continue;
            }
            let name = first_truthy_str(&[b.at("name")]);
            let input = b.at("input");
            match name.as_str() {
                "mcp__ccd_turn__update_plan" if !input.arr("items").is_empty() => {
                    steps = steps_from_items(input.arr("items"), "content", "title");
                }
                "mcp__ccd_turn__update_plan" => apply_plan_moves(&mut steps, input),
                "mcp__ccd_turn__wrap_up" => {
                    for step in steps.iter_mut() {
                        step.status = "done";
                    }
                }
                "TodoWrite" if !input.arr("todos").is_empty() => {
                    steps = steps_from_items(input.arr("todos"), "content", "title");
                }
                "TaskCreate" if input.t("subject") || input.t("description") => {
                    let id = b.at("id");
                    let key = if truthy(id) { js_str(id) } else { (task_map.len() + 1).to_string() };
                    let step = Step {
                        title: clean_short_title(
                            &first_truthy_str(&[input.at("subject"), input.at("description")]),
                            crate::util::tr("执行步骤", "Step"),
                            42,
                        ),
                        status: "pending",
                    };
                    match task_map.iter_mut().find(|(k, _)| *k == key) {
                        Some(slot) => slot.1 = step,
                        None => task_map.push((key, step)),
                    }
                }
                "TaskUpdate" if input.t("taskId") => {
                    let key = js_str(input.at("taskId"));
                    if let Some((_, existing)) = task_map.iter_mut().find(|(k, _)| *k == key) {
                        if input.t("status") {
                            existing.status = map_step_status(&js_str(input.at("status")));
                        }
                        if input.t("subject") {
                            existing.title =
                                clean_short_title(&js_str(input.at("subject")), &existing.title, 42);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    if steps.is_empty() && !task_map.is_empty() {
        let all: Vec<Step> = task_map.into_iter().map(|(_, s)| s).collect();
        steps = tail_slice(&all, 12).to_vec();
    }
    steps.truncate(12);
    let conclusions = final_replies_only(items);
    let files = recent_files(files, &conclusions);
    ClaudeTail { conclusions, plan: PlanInfo { steps, model, last_user_prompt }, question, next_step, files, activity, rewound }
}

fn claude_tail(jsonl_path: &str) -> Arc<ClaudeTail> {
    if jsonl_path.is_empty() {
        return Arc::new(ClaudeTail::default());
    }
    let path = Path::new(jsonl_path);
    let parsed = cached_parse(path, KIND_CLAUDE_TAIL, None, || {
        Parsed::ClaudeTail(Arc::new(parse_claude_tail(&read_digest(path, slim_claude_entry))))
    });
    match parsed {
        Some(Parsed::ClaudeTail(tail)) => tail,
        _ => Arc::new(ClaudeTail::default()),
    }
}

fn conclusion_messages(jsonl_path: &str, max_messages: usize) -> Vec<Msg> {
    let tail = claude_tail(jsonl_path);
    tail_slice(&tail.conclusions, max_messages).to_vec()
}

/// Conclusion-only chat messages (user prompts and tool-free assistant turns) from the tail of
/// a Claude transcript. JS default for `max_messages` is 16.
pub fn extract_conclusion_messages_from_claude_jsonl(jsonl_path: &str, max_messages: usize) -> Value {
    msgs_value(&conclusion_messages(jsonl_path, max_messages), &Clock::real())
}

/// `{ steps, model, lastUserPrompt }` from the tail of a Claude transcript.
pub fn extract_plan_from_claude_jsonl(jsonl_path: &str) -> Value {
    let tail = claude_tail(jsonl_path);
    json!({
        "steps": steps_value(&tail.plan.steps),
        "model": tail.plan.model,
        "lastUserPrompt": tail.plan.last_user_prompt,
    })
}

// ───────────────────────────────────── sessions ─────────────────────────────────────

#[derive(Clone, Debug, Default)]
struct Session {
    provider: &'static str,
    session_id: String,
    raw_conversation_id: Option<String>,
    cwd: Option<String>,
    name: Option<String>,
    kind: Option<String>,
    /// Started by a program, with no window of its own; and by which AI app, if known.
    background: bool,
    asker: Option<&'static str>,
    title: Option<String>,
    model: Option<String>,
    status: String,
    alive: bool,
    updated_at_ms: f64,
    updated_at: String,
    jsonl_path: Option<String>,
    steps: Vec<Step>,
    messages: Vec<Msg>,
    /// Sub-agents this session is running right now, straight from its logs.
    subagents: Vec<RealSub>,
    /// A multiple-choice question the session is waiting on, or Null.
    question: Value,
    /// Something the session is waiting for you to approve in its own app, or Null.
    approval: Value,
    /// The last turn's "next step" box (Claude desktop), or Null.
    next_step: Value,
    /// Files and pictures shown in the conversation, newest last.
    files: Vec<Value>,
    /// What it is doing right now, `{ text, at }`, or Null.
    activity: Value,
}

/// A sub-agent found in a session's own logs (never self-reported).
#[derive(Clone, Debug, Default, PartialEq)]
struct RealSub {
    /// Stable id of the sub-agent within its provider.
    key: String,
    name: String,
    /// The model of its most recent reply.
    model: Option<String>,
}

/// A sub-agent log older than this is treated as finished even when nothing says so.
const SUBAGENT_STALE_MS: f64 = 10.0 * 60_000.0;

/// A session counts as running while it has written output within this window.
const RECENT_OUTPUT_MS: f64 = 2.0 * 60_000.0;

fn re_last_model() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#""model"\s*:\s*"([^"<][^"]*)""#).unwrap())
}

/// Sub-agents of one Claude session that are still running: `<session>/subagents/agent-*.jsonl`
/// with a sibling `.meta.json` that is not `finished`.
fn claude_running_subagents(session_jsonl: &str, clock: &Clock) -> Vec<RealSub> {
    let Some(base) = session_jsonl.strip_suffix(".jsonl") else { return Vec::new() };
    let dir = node_join(base, "subagents");
    let Some((_, files)) = list_dir(&dir, ".jsonl") else { return Vec::new() };
    let mut subs = Vec::new();
    for name in files.iter() {
        let full = node_join(&dir, name);
        let Ok(meta) = fs::metadata(&full) else { continue };
        if clock.ms - mtime_ms_of(&meta) > SUBAGENT_STALE_MS {
            continue;
        }
        let key = name.trim_end_matches(".jsonl").to_string();
        let info = fs::read_to_string(node_join(&dir, &format!("{key}.meta.json")))
            .ok()
            .and_then(|raw| parse_json(&raw))
            .unwrap_or(Value::Null);
        if info.t("finished") {
            continue;
        }
        let tail = read_tail_text(Path::new(&full), 64 * 1024);
        let model = re_last_model()
            .captures_iter(&tail)
            .last()
            .map(|c| c[1].to_string())
            .or_else(|| info.opt_s("model").filter(|m| !m.is_empty()).map(str::to_string));
        let label = [info.opt_s("description"), info.opt_s("agentType")]
            .into_iter()
            .flatten()
            .find(|s| !s.is_empty())
            .unwrap_or("Sub-Agent");
        subs.push(RealSub { key, name: clean_short_title(label, "Sub-Agent", 24), model });
    }
    subs.sort_by(|a, b| a.key.cmp(&b.key));
    subs
}

fn put_opt(m: &mut Map<String, Value>, key: &str, v: &Option<String>) {
    if let Some(v) = v {
        m.insert(key.to_string(), Value::String(v.clone()));
    }
}

impl Session {
    fn is_busy(&self) -> bool {
        self.status == "busy" || self.status == "running"
    }

    /// `{ provider, sessionId, cwd, name, status, alive, updatedAt }` (undefined keys omitted).
    fn public_value(&self) -> Value {
        let mut m = Map::new();
        m.insert("provider".into(), self.provider.into());
        m.insert("sessionId".into(), self.session_id.clone().into());
        put_opt(&mut m, "cwd", &self.cwd);
        put_opt(&mut m, "name", &self.name);
        m.insert("status".into(), self.status.clone().into());
        m.insert("alive".into(), self.alive.into());
        m.insert("updatedAt".into(), self.updated_at.clone().into());
        Value::Object(m)
    }

    /// Shape returned by `listActiveClaudeSessions`.
    fn claude_list_value(&self) -> Value {
        let mut m = Map::new();
        m.insert("provider".into(), self.provider.into());
        m.insert("sessionId".into(), self.session_id.clone().into());
        put_opt(&mut m, "cwd", &self.cwd);
        put_opt(&mut m, "name", &self.name);
        put_opt(&mut m, "kind", &self.kind);
        m.insert("status".into(), self.status.clone().into());
        m.insert("alive".into(), self.alive.into());
        m.insert("updatedAt".into(), self.updated_at.clone().into());
        m.insert(
            "jsonlPath".into(),
            self.jsonl_path.clone().map(Value::String).unwrap_or(Value::Null),
        );
        Value::Object(m)
    }

    /// Shape returned by `listActiveAntigravitySessions` / `parseCodexRollout`.
    fn transcript_list_value(&self, clock: &Clock) -> Value {
        let mut m = Map::new();
        m.insert("provider".into(), self.provider.into());
        m.insert("sessionId".into(), self.session_id.clone().into());
        put_opt(&mut m, "rawConversationId", &self.raw_conversation_id);
        put_opt(&mut m, "cwd", &self.cwd);
        put_opt(&mut m, "name", &self.name);
        put_opt(&mut m, "title", &self.title);
        put_opt(&mut m, "model", &self.model);
        m.insert("status".into(), self.status.clone().into());
        m.insert("alive".into(), self.alive.into());
        m.insert("updatedAtMs".into(), crate::util::num(self.updated_at_ms));
        m.insert("updatedAt".into(), self.updated_at.clone().into());
        m.insert(
            "jsonlPath".into(),
            self.jsonl_path.clone().map(Value::String).unwrap_or(Value::Null),
        );
        m.insert("steps".into(), steps_value(&self.steps));
        m.insert("messages".into(), msgs_value(&self.messages, clock));
        Value::Object(m)
    }
}

fn home_base(options: &Value) -> String {
    match options.opt_s("homeDir") {
        Some(h) => h.to_string(),
        None => crate::util::home_dir().to_string_lossy().into_owned(),
    }
}

/// A directory option with a JS default parameter: absent → default, a non-empty string →
/// that path, anything else (null, "", wrong type) → `None` ("no such directory").
fn dir_option(options: &Value, key: &str, default_parts: &[&str]) -> Option<String> {
    match options.get(key) {
        None => {
            let mut p = home_base(options);
            for part in default_parts {
                p = node_join(&p, part);
            }
            Some(p)
        }
        Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
        Some(_) => None,
    }
}

// ───────────────────────────────────── Claude sessions ─────────────────────────────────────

struct ClaudeMeta {
    session_id: String,
    cwd: Option<String>,
    name: Option<String>,
    kind: Option<String>,
    status: Option<String>,
    updated_at_ms: f64,
    pid: Value,
    /// Started by a program (`claude -p`), with no window of its own.
    background: bool,
}

fn parse_claude_meta(path: &Path, len: u64) -> Option<ClaudeMeta> {
    if len > MAX_SESSION_META_BYTES {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    let parsed = parse_json(&text)?;
    let sid = parsed.at("sessionId");
    if !truthy(sid) {
        return None;
    }
    let string_of = |key: &str| parsed.at(key).as_str().map(str::to_string);
    let updated = [parsed.at("updatedAt"), parsed.at("startedAt")]
        .into_iter()
        .find(|v| truthy(v))
        .map(to_num)
        .unwrap_or(0.0);
    let background = is_background_record(&parsed);
    Some(ClaudeMeta {
        session_id: js_str(sid),
        cwd: string_of("cwd"),
        // Not names: "folder-4f", which Claude makes up for a run nobody named, and the start of
        // a message from the bus, cut off before it says what is asked.
        name: string_of("name").filter(|n| !is_relayed(n) && !(background && parsed.s("nameSource") == "derived")),
        kind: string_of("kind"),
        status: string_of("status"),
        updated_at_ms: updated,
        pid: parsed.at("pid").clone(),
        background,
    })
}

/// A run started by a program: the desktop app names its own window (`hostSessionId`) and a
/// terminal says `cli`.
fn is_background_record(record: &Value) -> bool {
    record.t("entrypoint") && record.s("entrypoint") != "cli" && !record.t("hostSessionId")
}

/// The AI app whose process started `pid`, if one did. Asked once per process.
fn started_by(pid: &Value) -> Option<&'static str> {
    static SEEN: Mutex<Option<HashMap<i64, Option<&'static str>>>> = Mutex::new(None);
    let pid = pid.as_i64()?;
    if let Some(known) = SEEN.lock().unwrap_or_else(|p| p.into_inner()).get_or_insert_with(HashMap::new).get(&pid) {
        return *known;
    }
    let mut found = None;
    let mut at = pid;
    for _ in 0..8 {
        let Ok(out) = std::process::Command::new("/bin/ps").args(["-o", "ppid=,comm=", "-p", &at.to_string()]).output() else { break };
        let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let Some((parent, command)) = text.split_once(' ') else { break };
        if at != pid {
            found = [("Antigravity.app", "Antigravity"), ("Codex.app", "Codex"), ("ChatGPT.app", "Codex"), ("Claude.app", "Claude")]
                .into_iter()
                .find(|(app, _)| command.contains(app))
                .map(|(_, name)| name);
        }
        match parent.parse::<i64>() {
            Ok(p) if p > 1 && found.is_none() => at = p,
            _ => break,
        }
    }
    let mut seen = SEEN.lock().unwrap_or_else(|p| p.into_inner());
    let seen = seen.get_or_insert_with(HashMap::new);
    if seen.len() > 500 {
        seen.clear();
    }
    seen.insert(pid, found);
    found
}

#[cfg(unix)]
extern "C" {
    fn kill(pid: i32, sig: i32) -> i32;
    fn access(path: *const std::os::raw::c_char, mode: i32) -> i32;
}

/// JS `isPidAlive(pid)`: only positive integers above 1 can be alive.
fn pid_alive(pid: &Value) -> bool {
    if pid.is_null() {
        return false;
    }
    let n = to_num(pid);
    if !n.is_finite() || n.fract() != 0.0 || n <= 1.0 || n > i64::MAX as f64 {
        return false;
    }
    crate::watcher::is_pid_alive(n as i64)
}

/// One walk of `projects_dir` in the JS order (depth-first, last pushed directory first) that
/// records, for each wanted session id, the first `<id>.jsonl` it meets.
fn find_jsonl_for_sessions(projects_dir: &str, session_ids: &[String]) -> HashMap<String, String> {
    let mut found: HashMap<String, String> = HashMap::new();
    let mut wanted: HashMap<String, &String> = session_ids
        .iter()
        .filter(|sid| !sid.is_empty())
        .map(|sid| (format!("{sid}.jsonl"), sid))
        .collect();
    if wanted.is_empty() {
        return found;
    }
    let mut stack = vec![projects_dir.to_string()];
    while let Some(dir) = stack.pop() {
        let Some((dirs, files)) = list_dir(&dir, ".jsonl") else { continue };
        for name in files.iter() {
            if let Some(sid) = wanted.remove(name) {
                found.insert(sid.clone(), node_join(&dir, name));
                if wanted.is_empty() {
                    return found;
                }
            }
        }
        for name in dirs.iter() {
            stack.push(node_join(&dir, name));
        }
    }
    found
}

fn list_claude(options: &Value, clock: &Clock, resolve_jsonl: bool) -> Vec<Session> {
    let Some(sessions_dir) = dir_option(options, "sessionsDir", &[".claude", "sessions"]) else {
        return Vec::new();
    };
    let projects_dir = dir_option(options, "projectsDir", &[".claude", "projects"]);
    let max_sessions = options.get("maxSessions").map(to_num).unwrap_or(12.0);
    let include_ephemeral = options.t("includeEphemeral");

    let Some((_, files)) = list_dir(&sessions_dir, ".json") else { return Vec::new() };

    struct Rec {
        meta: Arc<ClaudeMeta>,
        status: String,
        alive: bool,
    }
    let mut by_id: Vec<Rec> = Vec::new();
    for name in files.iter() {
        let full = node_join(&sessions_dir, name);
        let path = Path::new(&full);
        let Ok(file_meta) = fs::metadata(path) else { continue };
        let len = file_meta.len();
        let parsed = cached_parse(path, KIND_CLAUDE_META, Some(file_meta), || {
            Parsed::ClaudeMeta(parse_claude_meta(path, len).map(Arc::new))
        });
        let Some(Parsed::ClaudeMeta(Some(meta))) = parsed else { continue };
        if !include_ephemeral && is_ephemeral_temp_path(meta.cwd.as_deref().unwrap_or("")) {
            continue;
        }
        let alive = pid_alive(&meta.pid);
        if !alive && clock.ms - meta.updated_at_ms > 24.0 * 3_600_000.0 {
            continue;
        }
        // Claude writes its own busy/idle; a dead process is never busy whatever it last wrote.
        let status = match &meta.status {
            Some(s) if alive => s.clone(),
            _ => "idle".to_string(),
        };
        let rec = Rec { meta, status, alive };
        match by_id.iter_mut().find(|r| r.meta.session_id == rec.meta.session_id) {
            None => by_id.push(rec),
            Some(prev) => {
                if (rec.alive && !prev.alive) || rec.meta.updated_at_ms > prev.meta.updated_at_ms {
                    *prev = rec;
                }
            }
        }
    }

    // `b.updatedAtMs - a.updatedAtMs` with NaN compares as "equal" in JS; a NaN is ordered
    // last here so the comparator stays a total order.
    let sort_key = |r: &Rec| if r.meta.updated_at_ms.is_nan() { f64::NEG_INFINITY } else { r.meta.updated_at_ms };
    by_id.sort_by(|a, b| {
        let a_busy = a.status == "busy" || a.status == "running";
        let b_busy = b.status == "busy" || b.status == "running";
        b.alive
            .cmp(&a.alive)
            .then(b_busy.cmp(&a_busy))
            .then(sort_key(b).total_cmp(&sort_key(a)))
    });
    by_id.truncate(slice_end(by_id.len(), max_sessions));

    let mut jsonl: HashMap<String, String> = HashMap::new();
    if resolve_jsonl {
        if let Some(projects_dir) = &projects_dir {
            let ids: Vec<String> = by_id.iter().map(|r| r.meta.session_id.clone()).collect();
            jsonl = find_jsonl_for_sessions(projects_dir, &ids);
        }
    }

    let now_iso = clock.iso();
    by_id
        .into_iter()
        .map(|r| {
            let ms = r.meta.updated_at_ms;
            let updated_at = if ms != 0.0 && !ms.is_nan() {
                iso_from_f64(ms, &now_iso)
            } else {
                now_iso.clone()
            };
            Session {
                provider: "claude",
                session_id: r.meta.session_id.clone(),
                cwd: r.meta.cwd.clone(),
                name: r.meta.name.clone(),
                kind: r.meta.kind.clone(),
                background: r.meta.background,
                asker: if r.meta.background && r.alive && resolve_jsonl { started_by(&r.meta.pid) } else { None },
                status: r.status,
                alive: r.alive,
                updated_at_ms: ms,
                updated_at,
                jsonl_path: jsonl.remove(&r.meta.session_id),
                ..Session::default()
            }
        })
        .collect()
}

/// Keeps the board to about 120 messages, oldest out first, but never takes a session's latest
/// 16: a busy session must not empty the chat of a quiet one, and what a log's tail still holds
/// would only come back on the next look.
fn trim_messages(messages: &mut Vec<Value>) {
    let mut over = messages.len().saturating_sub(120);
    if over == 0 {
        return;
    }
    let key = |m: &Value| m.opt_s("sessionId").or_else(|| m.opt_s("relatedTrackId")).unwrap_or("").to_string();
    let mut left: HashMap<String, usize> = HashMap::new();
    for m in messages.iter() {
        *left.entry(key(m)).or_default() += 1;
    }
    messages.retain(|m| {
        let n = left.entry(key(m)).or_default();
        if over == 0 || *n <= 16 {
            return true;
        }
        *n -= 1;
        over -= 1;
        false
    });
}

/// Claude drops a session from its list the moment it exits, often before its last reply was
/// read. Each such session is looked at once more, as idle: its saved snapshot then says it is
/// closed, and it is not taken up again.
fn just_closed_claude(state: &Value, listed: &[Session], options: &Value, clock: &Clock) -> Vec<Session> {
    let mut out: Vec<Session> = Vec::new();
    for hs in state.arr("tracks").iter().map(|t| t.at("harnessSession")) {
        let sid = hs.s("sessionId");
        let recent = clock.ms - date_parse(hs.at("updatedAt")) < 24.0 * 3_600_000.0;
        if hs.s("provider") != "claude" || !hs.t("alive") || !recent || listed.iter().chain(&out).any(|s| s.session_id == sid) {
            continue;
        }
        let Some(projects) = dir_option(options, "projectsDir", &[".claude", "projects"]) else { continue };
        let Some(path) = find_jsonl_for_sessions(&projects, &[sid.to_string()]).remove(sid) else { continue };
        let ms = fs::metadata(&path).map(|m| mtime_ms_of(&m)).unwrap_or(clock.ms);
        out.push(Session {
            provider: "claude",
            session_id: sid.to_string(),
            cwd: hs.opt_s("cwd").map(str::to_string),
            name: hs.opt_s("name").map(str::to_string),
            status: "idle".to_string(),
            alive: false,
            updated_at_ms: ms,
            updated_at: iso_from_f64(ms, &clock.iso()),
            jsonl_path: Some(path),
            ..Session::default()
        });
    }
    out
}

/// Live (or recently updated) Claude sessions from `~/.claude/sessions/*.json`.
/// Options: `sessionsDir`, `projectsDir`, `maxSessions` (12), `includeEphemeral` (false).
pub fn list_active_claude_sessions(options: &Value) -> Value {
    let clock = Clock::from_options(options);
    Value::Array(list_claude(options, &clock, true).iter().map(Session::claude_list_value).collect())
}

/// First entry of `list_active_claude_sessions`, or `null`.
pub fn find_active_claude_session(options: &Value) -> Value {
    let clock = Clock::from_options(options);
    list_claude(options, &clock, true)
        .first()
        .map(Session::claude_list_value)
        .unwrap_or(Value::Null)
}

// ───────────────────────────────────── Antigravity ─────────────────────────────────────

fn extract_user_request_text(content: &Value) -> String {
    let raw = first_truthy_str(&[content]);
    let inner = match re_user_request().captures(&raw) {
        Some(caps) => caps.get(1).map(|m| m.as_str()).unwrap_or(""),
        None => raw.as_str(),
    };
    js_trim(inner).to_string()
}

struct AgyParsed {
    model: String,
    steps: Vec<Step>,
    has_running_step: bool,
    focus: String,
    last_user_prompt: String,
    last_step_is_user_input: bool,
    last_had_tool_calls: bool,
    activity: Value,
    messages: Vec<Msg>,
}

fn step_index_or(entry: &Value, key: &str, fallback: usize) -> String {
    match entry.get(key) {
        Some(v) if !v.is_null() => js_str(v),
        _ => fallback.to_string(),
    }
}

fn parse_agy_file(path: &Path) -> Option<AgyParsed> {
    let head = read_head_text(path, MAX_HEAD_BYTES);
    let first_line = js_trim(head.split('\n').next().unwrap_or(""));
    if first_line.is_empty() {
        return None;
    }
    let first = parse_json(first_line)?;
    // Only promote top-level user conversations (skip subagent/internal transcripts)
    if first.at("type").as_str() != Some("USER_INPUT")
        || first.at("source").as_str() != Some("USER_EXPLICIT")
    {
        return None;
    }
    let raw = read_tail_text(path, MAX_TAIL_BYTES);
    if raw.is_empty() {
        return None;
    }

    let mut model = "gemini-4-neon-high".to_string();
    let mut steps: Vec<Step> = Vec::new();
    let mut focus = String::new();
    let mut last_user_prompt = extract_user_request_text(first.at("content"));
    let mut last_step_is_user_input = false;
    let mut last_had_tool_calls = false;
    let mut activity = Value::Null;
    let mut messages: Vec<Msg> = Vec::new();

    for line in raw.split('\n') {
        let trimmed = js_trim(line);
        if trimmed.is_empty() {
            continue;
        }
        let Some(entry) = parse_json(trimmed) else { continue };
        if !entry.is_object() {
            continue;
        }
        let ts = truthy_clone(entry.at("created_at"));
        let entry_type = entry.at("type");
        if truthy(entry_type) {
            last_step_is_user_input = entry_type.as_str() == Some("USER_INPUT");
        }

        if entry_type.as_str() == Some("USER_INPUT")
            && entry.at("source").as_str() == Some("USER_EXPLICIT")
        {
            let text = extract_user_request_text(entry.at("content"));
            if !text.is_empty() {
                messages.push(Msg {
                    external_id: format!("agy-u:{}", step_index_or(&entry, "step_index", messages.len())),
                    role: "user",
                    kind: None,
                    content: u16_prefix(&text, MAX_USER_CHARS).to_string(),
                    timestamp: ts,
                });
                last_user_prompt = text;
            }
            last_had_tool_calls = false;
            continue;
        }

        if entry_type.as_str() == Some("PLANNER_RESPONSE") {
            if let Some(m) = entry.at("model").as_str().filter(|m| !m.is_empty()) {
                model = m.to_string();
            }
            let tool_calls = entry.arr("tool_calls");
            last_had_tool_calls = !tool_calls.is_empty();
            for tc in tool_calls {
                let name = tc.at("name").as_str();
                let args = tc.at("args");
                if let Some(text) = describe_agy_call(name.unwrap_or(""), args) {
                    activity = json!({ "text": text, "at": entry.at("created_at").clone() });
                }
                if name == Some("update_steps") && args.t("steps") {
                    let raw_steps = args.at("steps");
                    let parsed_steps = match raw_steps {
                        Value::String(s) => parse_json(s),
                        other => Some(other.clone()),
                    };
                    if let Some(list) = parsed_steps.as_ref().and_then(Value::as_array) {
                        if !list.is_empty() {
                            steps = steps_from_items(list, "title", "title");
                        }
                    }
                } else if name == Some("update_focus") && args.t("focus") {
                    focus = js_trim(&js_str(args.at("focus"))).to_string();
                }
            }
            if !last_had_tool_calls {
                activity = Value::Null;
                if let Some(content) = entry.at("content").as_str() {
                    let content = js_trim(content);
                    if !content.is_empty() {
                        messages.push(Msg {
                            external_id: format!(
                                "agy-a:{}",
                                step_index_or(&entry, "step_index", messages.len())
                            ),
                            role: "master",
                            kind: Some("brief"),
                            content: u16_prefix(content, 1200).to_string(),
                            timestamp: ts,
                        });
                    }
                }
            }
        }
    }

    let has_running_step = steps.iter().any(|s| s.status == "running");
    steps.truncate(12);
    let messages = tail_slice(&messages, 12).to_vec();
    Some(AgyParsed {
        model,
        steps,
        has_running_step,
        focus,
        last_user_prompt,
        last_step_is_user_input,
        last_had_tool_calls,
        activity,
        messages,
    })
}

fn agy_parsed(jsonl_path: &str, meta: Option<fs::Metadata>) -> Option<Arc<AgyParsed>> {
    if jsonl_path.is_empty() {
        return None;
    }
    let path = Path::new(jsonl_path);
    match cached_parse(path, KIND_AGY, meta, || Parsed::Agy(parse_agy_file(path).map(Arc::new))) {
        Some(Parsed::Agy(parsed)) => parsed,
        _ => None,
    }
}

fn agy_status(parsed: &AgyParsed, mtime_ms: f64, clock: &Clock) -> (&'static str, bool) {
    let age_ms = clock.ms - mtime_ms;
    let busy = age_ms < RECENT_OUTPUT_MS
        && (parsed.last_had_tool_calls || parsed.last_step_is_user_input || parsed.has_running_step);
    (if busy { "busy" } else { "idle" }, age_ms < 45.0 * 60_000.0)
}

/// `{ model, steps, focus, lastUserPrompt, status, alive, messages }` or `null`.
/// `mtime_ms = None` means "modified just now" (the JS default argument).
pub fn parse_antigravity_transcript(jsonl_path: &str, mtime_ms: Option<f64>) -> Value {
    let clock = Clock::real();
    let Some(parsed) = agy_parsed(jsonl_path, None) else { return Value::Null };
    let (status, alive) = agy_status(&parsed, mtime_ms.unwrap_or(clock.ms), &clock);
    json!({
        "model": parsed.model,
        "steps": steps_value(&parsed.steps),
        "focus": parsed.focus,
        "lastUserPrompt": parsed.last_user_prompt,
        "status": status,
        "alive": alive,
        "messages": msgs_value(&parsed.messages, &clock),
    })
}

fn sort_recent_first(candidates: &mut [Session]) {
    let key = |s: &Session| if s.updated_at_ms.is_nan() { f64::NEG_INFINITY } else { s.updated_at_ms };
    candidates.sort_by(|a, b| key(b).total_cmp(&key(a)));
}

fn re_agy_sender() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"sender=([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}) \S+ content=([^\n\\]*)")
            .unwrap()
    })
}

/// Hangs each running Antigravity sub-agent on the conversation that started it. A sub-agent
/// started with `invoke_subagent` names its parent in its first message; a swarm worker does
/// not, so its parent is the conversation whose log records adding it.
fn attach_agy_subagents(sessions: &mut [Session], mut children: Vec<(String, String)>) {
    if sessions.is_empty() {
        return;
    }
    children.sort();
    let mut tails: Vec<Option<String>> = vec![None; sessions.len()];
    for (child_id, log_path) in children {
        let path = Path::new(&log_path);
        let head = read_head_text(path, MAX_HEAD_BYTES);
        let model = re_last_model()
            .captures_iter(&read_tail_text(path, 64 * 1024))
            .last()
            .map(|c| c[1].to_string());
        let mut name = "Sub-Agent".to_string();
        let mut parent: Option<usize> = None;
        if let Some(c) = re_agy_sender().captures(&head) {
            let sender = format!("agy-{}", &c[1]);
            parent = sessions.iter().position(|s| s.session_id == sender);
            name = clean_short_title(&c[2], "Sub-Agent", 24);
        }
        if parent.is_none() {
            for (i, session) in sessions.iter().enumerate() {
                let tail = tails[i].get_or_insert_with(|| match &session.jsonl_path {
                    Some(p) => read_tail_text(Path::new(p), MAX_TAIL_BYTES),
                    None => String::new(),
                });
                let Some(at) = tail.rfind(&child_id) else { continue };
                parent = Some(i);
                // `{"status":"added","name":"opus-parent","model":…,"conversation_id":"<id>"`
                let mut from = at.saturating_sub(400);
                while !tail.is_char_boundary(from) {
                    from += 1;
                }
                if let Some(c) = re_agy_worker_name().captures_iter(&tail[from..at]).last() {
                    name = clean_short_title(&c[1], "Sub-Agent", 24);
                }
                break;
            }
        }
        if let Some(i) = parent {
            sessions[i].subagents.push(RealSub { key: child_id, name, model });
        }
    }
}

fn re_agy_worker_name() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"name\\*"\s*:\s*\\*"([^"\\]+)"#).unwrap())
}

/// What Antigravity shows as a conversation's files: the documents and pictures it made (in the
/// conversation's folder) and what you uploaded to it. Newest last.
fn agy_conversation_files(dir: &str) -> Vec<Value> {
    let mut found: Vec<(f64, Value)> = Vec::new();
    let mut walk = vec![(dir.to_string(), 0usize, "agent")];
    while let Some((d, depth, from)) = walk.pop() {
        let Ok(entries) = fs::read_dir(&d) else { continue };
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let path = e.path().to_string_lossy().into_owned();
            let Ok(meta) = e.metadata() else { continue };
            if meta.is_dir() {
                if name == ".user_uploaded" {
                    walk.push((path, depth + 1, "user"));
                } else if depth < 1 && !name.starts_with('.') && name != "scratch" {
                    walk.push((path, depth + 1, from));
                }
                continue;
            }
            if name.starts_with('.') || name.ends_with(".resolved") || name.contains(".metadata") {
                continue;
            }
            let ms = mtime_ms_of(&meta);
            found.push((ms, file_entry(&path, from, &Value::from(iso_from_f64(ms, "")), None)));
        }
    }
    found.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    newest_files(found.into_iter().map(|(_, v)| v).collect(), 8)
}

/// Antigravity's own folder for each conversation (`conversation_summaries.db` next to the
/// brain dir: `workspace_uris`, a JSON list of `file://` URIs). The transcripts don't carry it.
/// Read with the system `sqlite3` (read-only, immutable), once per change of the file.
fn agy_workspaces(brain_dir: &str) -> HashMap<String, String> {
    static C: OnceLock<Mutex<(f64, HashMap<String, String>)>> = OnceLock::new();
    let cell = C.get_or_init(|| Mutex::new((-1.0, HashMap::new())));
    let db = Path::new(brain_dir).parent().map(|p| p.join("conversation_summaries.db"));
    let Some(db) = db else { return HashMap::new() };
    let Ok(meta) = fs::metadata(&db) else { return HashMap::new() };
    let stamp = mtime_ms_of(&meta);
    let mut cache = cell.lock().unwrap_or_else(|e| e.into_inner());
    if cache.0 == stamp {
        return cache.1.clone();
    }
    let mut map = HashMap::new();
    let uri = format!("file:{}?immutable=1", db.to_string_lossy());
    let out = std::process::Command::new("/usr/bin/sqlite3")
        .args(["-readonly", "-separator", "\t", &uri, "select conversation_id, workspace_uris from conversation_summaries"])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output();
    if let Ok(out) = out {
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let Some((id, uris)) = line.split_once('\t') else { continue };
            let first = serde_json::from_str::<Vec<String>>(uris).ok().and_then(|v| v.into_iter().next());
            if let Some(path) = first.as_deref().and_then(|u| u.strip_prefix("file://")) {
                let path = crate::http::percent_decode(path, false);
                if !path.is_empty() {
                    map.insert(id.to_string(), path.trim_end_matches('/').to_string());
                }
            }
        }
    }
    *cache = (stamp, map.clone());
    map
}

fn list_agy(brain_dir: Option<String>, max_age_ms: f64, max_sessions: f64, clock: &Clock) -> Vec<Session> {
    let Some(brain_dir) = brain_dir else { return Vec::new() };
    let Some((dirs, _)) = list_dir(&brain_dir, ".jsonl") else { return Vec::new() };
    let now_iso = clock.iso();
    let mut candidates: Vec<Session> = Vec::new();
    let mut children: Vec<(String, String)> = Vec::new();
    let workspaces = agy_workspaces(&brain_dir);
    for name in dirs.iter() {
        let log_path = node_join(
            &node_join(&node_join(&node_join(&brain_dir, name), ".system_generated"), "logs"),
            "transcript.jsonl",
        );
        let Ok(meta) = fs::metadata(&log_path) else { continue };
        let mtime_ms = mtime_ms_of(&meta);
        if clock.ms - mtime_ms > max_age_ms {
            continue;
        }
        let Some(parsed) = agy_parsed(&log_path, Some(meta)) else {
            // Not a top-level conversation: a sub-agent, running if its log is still moving.
            if clock.ms - mtime_ms < 90_000.0 {
                children.push((name.clone(), log_path));
            }
            continue;
        };
        let (status, alive) = agy_status(&parsed, mtime_ms, clock);
        let focus_or_prompt = if parsed.focus.is_empty() { &parsed.last_user_prompt } else { &parsed.focus };
        let title_raw = if !parsed.focus.is_empty() {
            parsed.focus.as_str()
        } else {
            let first_sentence = parsed
                .last_user_prompt
                .split(['。', '！', '？', '\n'])
                .next()
                .unwrap_or("");
            if first_sentence.is_empty() {
                parsed.last_user_prompt.as_str()
            } else {
                first_sentence
            }
        };
        candidates.push(Session {
            provider: "antigravity",
            session_id: format!("agy-{name}"),
            raw_conversation_id: Some(name.clone()),
            name: Some(clean_short_title(focus_or_prompt, crate::util::tr("Antigravity 对话", "Antigravity chat"), 22)),
            title: Some(clean_short_title(title_raw, crate::util::tr("Antigravity 当前任务", "Antigravity task"), 26)),
            model: Some(parsed.model.clone()),
            status: status.to_string(),
            alive,
            updated_at_ms: mtime_ms,
            updated_at: iso_from_f64(mtime_ms, &now_iso),
            jsonl_path: Some(log_path),
            steps: parsed.steps.clone(),
            activity: parsed.activity.clone(),
            messages: parsed.messages.clone(),
            files: agy_conversation_files(&node_join(&brain_dir, name)),
            cwd: workspaces.get(name.as_str()).cloned(),
            ..Session::default()
        });
    }
    sort_recent_first(&mut candidates);
    candidates.truncate(slice_end(candidates.len(), max_sessions));
    attach_agy_subagents(&mut candidates, children);
    candidates
}

/// Recently active top-level Antigravity conversations.
/// Options: `brainDir`, `maxAgeMs` (45 min), `maxSessions` (4).
pub fn list_active_antigravity_sessions(options: &Value) -> Value {
    let clock = Clock::from_options(options);
    let sessions = list_agy(
        dir_option(options, "brainDir", &[".gemini", "antigravity", "brain"]),
        options.get("maxAgeMs").map(to_num).unwrap_or(45.0 * 60_000.0),
        options.get("maxSessions").map(to_num).unwrap_or(4.0),
        &clock,
    );
    Value::Array(sessions.iter().map(|s| s.transcript_list_value(&clock)).collect())
}

// ───────────────────────────────────── Codex ─────────────────────────────────────

struct CodexParsed {
    cwd: Option<String>,
    session_id: String,
    steps: Vec<Step>,
    last_user_prompt: String,
    last_is_task_complete: bool,
    /// From Codex's own turn events: `Some(true)` after `task_started`, `Some(false)` after
    /// `task_complete` / `turn_aborted`, `None` when the log has neither.
    in_turn: Option<bool>,
    messages: Vec<Msg>,
    /// The model named by the most recent turn, when the log has one.
    model: Option<String>,
    /// Set on a sub-agent rollout: the session id of the conversation that spawned it.
    parent_id: Option<String>,
    nickname: Option<String>,
    /// A question the conversation asked you (`request_user_input`) and you have not answered.
    question: Value,
    /// Pictures you sent it, newest last.
    files: Vec<Value>,
    activity: Value,
}

fn parse_codex_file(path: &Path, jsonl_path: &str) -> Option<CodexParsed> {
    let head = read_first_line(path, MAX_FIRST_LINE_BYTES);
    let first_line = js_trim(&head);
    if first_line.is_empty() {
        return None;
    }
    let meta = parse_json(first_line)?;
    let payload = meta.at("payload");
    if meta.at("type").as_str() != Some("session_meta") || !truthy(payload) {
        return None;
    }
    // A child rollout belongs to its parent's track, never to a track of its own.
    let parent_id = payload.opt_s("parent_thread_id").filter(|p| !p.is_empty()).map(str::to_string);
    let nickname = [payload.opt_s("agent_nickname"), payload.opt_s("agent_path")]
        .into_iter()
        .flatten()
        .find(|n| !n.is_empty())
        .map(|n| node_basename(n, None));
    let cwd = payload.at("cwd").as_str().map(str::to_string);
    let session_id = [payload.at("id"), payload.at("session_id")]
        .into_iter()
        .find(|v| truthy(v))
        .map(js_str)
        .unwrap_or_else(|| node_basename(jsonl_path, Some(".jsonl")));

    let raw = read_digest(path, slim_codex_entry);
    if raw.is_empty() {
        return None;
    }

    let mut steps: Vec<Step> = Vec::new();
    let mut last_user_prompt = String::new();
    let mut last_is_task_complete = false;
    let mut activity = Value::Null;
    let mut in_turn: Option<bool> = None;
    let mut messages: Vec<Msg> = Vec::new();
    let mut model: Option<String> = None;
    let mut question = Value::Null;
    let mut files: Vec<Value> = Vec::new();

    for line in raw.split('\n') {
        let trimmed = js_trim(line);
        if trimmed.is_empty() {
            continue;
        }
        let Some(entry) = parse_json(trimmed) else { continue };
        if !entry.is_object() {
            continue;
        }
        let ts = truthy_clone(entry.at("timestamp"));
        let p = entry.at("payload");
        let entry_type = entry.at("type").as_str();
        let p_type = p.at("type").as_str();
        if matches!(entry_type, Some("turn_context" | "token_usage_record")) {
            if let Some(m) = p.opt_s("model").filter(|m| !m.is_empty()) {
                model = Some(m.to_string());
            }
        }
        last_is_task_complete = entry_type == Some("event_msg") && p_type == Some("task_complete");
        if entry_type == Some("event_msg") {
            match p_type {
                Some("task_started" | "turn_started") => in_turn = Some(true),
                Some("task_complete" | "turn_complete" | "turn_aborted") => {
                    in_turn = Some(false);
                    activity = Value::Null;
                }
                _ => {}
            }
        }

        if entry_type != Some("response_item") {
            continue;
        }
        if matches!(p_type, Some("function_call" | "custom_tool_call")) {
            if let Some(text) = describe_codex_call(p) {
                activity = json!({ "text": text, "at": entry.at("timestamp").clone() });
            }
        }
        if p_type == Some("function_call")
            && matches!(p.at("name").as_str(), Some("request_user_input" | "request_user_input_async"))
        {
            let args = match p.at("arguments") {
                Value::String(s) => parse_json(s).unwrap_or(Value::Null),
                other => other.clone(),
            };
            let questions: Vec<Value> = args
                .arr("questions")
                .iter()
                .filter_map(|q| {
                    let text = q.opt_s("title").or_else(|| q.opt_s("question")).filter(|t| !t.is_empty())?;
                    let options: Vec<Value> = q
                        .arr("options")
                        .iter()
                        .filter_map(|o| o.as_str().or_else(|| o.opt_s("label")).map(|l| json!({ "label": l })))
                        .collect();
                    Some(json!({ "question": text, "header": q.at("header").clone(), "multiSelect": false, "options": options }))
                })
                .collect();
            if !questions.is_empty() {
                question = json!({ "toolUseId": p.at("call_id").clone(), "askedAt": ts.clone(), "provider": "codex", "questions": questions });
            }
        } else if p_type == Some("function_call") && p.at("name").as_str() == Some("update_plan") {
            let args = match p.at("arguments") {
                Value::String(s) => parse_json(s),
                other => Some(other.clone()),
            };
            if let Some(args) = args {
                let list = args.arr("plan");
                if !list.is_empty() {
                    steps = steps_from_items(list, "step", "title");
                }
            }
        } else if p_type == Some("message") {
            if p.at("role").as_str() == Some("user") {
                for c in p.arr("content") {
                    if c.s("type") != "input_image" {
                        continue;
                    }
                    let url = c.s("image_url");
                    if let Some((head, data)) = url.strip_prefix("data:").and_then(|u| u.split_once(";base64,")) {
                        if let Some(path) = save_log_image(data, head) {
                            files.push(file_entry(&path, "user", ts.as_ref().unwrap_or(&Value::Null), None));
                        }
                    } else if url.starts_with('/') {
                        files.push(file_entry(url, "user", ts.as_ref().unwrap_or(&Value::Null), None));
                    }
                }
            }
            let text = p
                .at("content")
                .as_array()
                .map(|content| {
                    content
                        .iter()
                        .filter_map(|c| c.at("text").as_str())
                        .map(js_trim)
                        .filter(|t| !t.is_empty())
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .unwrap_or_default();
            if text.is_empty() {
                continue;
            }
            let role = p.at("role").as_str();
            if role == Some("user") && !re_codex_noise().is_match(&text) {
                // Your next message is the answer to whatever it asked.
                question = Value::Null;
                messages.push(Msg {
                    external_id: format!("codex-u:{}", step_index_or(&entry, "ordinal", messages.len())),
                    role: "user",
                    kind: None,
                    content: u16_prefix(&text, MAX_USER_CHARS).to_string(),
                    timestamp: ts,
                });
                if last_user_prompt.is_empty() || !is_relayed(&text) {
                    last_user_prompt = text;
                }
            } else if role == Some("assistant") && p.at("phase").as_str() != Some("commentary") {
                messages.push(Msg {
                    external_id: format!("codex-a:{}", step_index_or(&entry, "ordinal", messages.len())),
                    role: "master",
                    kind: Some("brief"),
                    content: u16_prefix(&text, MAX_REPLY_CHARS).to_string(),
                    timestamp: ts,
                });
            }
        }
    }

    steps.truncate(12);
    let messages = tail_slice(&messages, 12).to_vec();
    let files = recent_files(files, &messages);
    Some(CodexParsed { cwd, session_id, steps, last_user_prompt, last_is_task_complete, in_turn, messages, model, parent_id, nickname, question, files, activity })
}

fn codex_parsed(jsonl_path: &str, meta: Option<fs::Metadata>) -> Option<Arc<CodexParsed>> {
    if jsonl_path.is_empty() {
        return None;
    }
    let path = Path::new(jsonl_path);
    match cached_parse(path, KIND_CODEX, meta, || {
        Parsed::Codex(parse_codex_file(path, jsonl_path).map(Arc::new))
    }) {
        Some(Parsed::Codex(Some(parsed))) => Some(parsed),
        _ => None,
    }
}

fn codex_session(
    jsonl_path: &str,
    meta: Option<fs::Metadata>,
    mtime_ms: f64,
    clock: &Clock,
) -> Option<Session> {
    let parsed = codex_parsed(jsonl_path, meta)?;
    if parsed.parent_id.is_some() {
        return None;
    }
    let age_ms = clock.ms - mtime_ms;
    // Codex says itself when a turn starts and ends; a long tool run in between still counts
    // (up to half an hour, so a crashed turn does not stay "running" forever).
    let busy = match parsed.in_turn {
        Some(in_turn) => in_turn && age_ms < 30.0 * 60_000.0,
        None => age_ms < RECENT_OUTPUT_MS && !parsed.last_is_task_complete,
    };
    let cwd_base = parsed.cwd.as_deref().filter(|c| !c.is_empty()).map(|c| node_basename(c, None));
    let name = match &cwd_base {
        Some(base) => base.clone(),
        None => clean_short_title(&asked_title(&parsed.last_user_prompt, None), "Codex", 20),
    };
    let title_fallback = match &cwd_base {
        Some(base) => crate::trf!("{base} 任务", "{base} task"),
        None => crate::util::tr("Codex 任务", "Codex task").to_string(),
    };
    Some(Session {
        provider: "codex",
        session_id: format!("codex-{}", parsed.session_id),
        cwd: parsed.cwd.clone(),
        name: Some(name),
        title: Some(clean_short_title(&asked_title(&parsed.last_user_prompt, None), &title_fallback, 34)),
        model: Some(parsed.model.clone().unwrap_or_else(|| "gpt-5.4-codex".to_string())),
        status: if busy { "busy" } else { "idle" }.to_string(),
        alive: age_ms < 45.0 * 60_000.0,
        updated_at_ms: mtime_ms,
        updated_at: iso_from_f64(mtime_ms, &clock.iso()),
        jsonl_path: Some(jsonl_path.to_string()),
        steps: parsed.steps.clone(),
        messages: parsed.messages.clone(),
        question: parsed.question.clone(),
        files: parsed.files.clone(),
        activity: parsed.activity.clone(),
        ..Session::default()
    })
}

/// One Codex rollout as a session object, or `null` (not a top-level rollout / unreadable).
/// `mtime_ms = None` means "modified just now" (the JS default argument).
pub fn parse_codex_rollout(jsonl_path: &str, mtime_ms: Option<f64>) -> Value {
    let clock = Clock::real();
    codex_session(jsonl_path, None, mtime_ms.unwrap_or(clock.ms), &clock)
        .map(|s| s.transcript_list_value(&clock))
        .unwrap_or(Value::Null)
}

fn list_codex(
    codex_dir: Option<String>,
    max_age_ms: f64,
    max_sessions: f64,
    include_ephemeral: bool,
    clock: &Clock,
) -> Vec<Session> {
    let Some(codex_dir) = codex_dir else { return Vec::new() };
    if !Path::new(&codex_dir).exists() {
        return Vec::new();
    }
    let mut candidates: Vec<Session> = Vec::new();
    let mut children: Vec<(String, RealSub)> = Vec::new();
    let mut stack = vec![codex_dir];
    while let Some(dir) = stack.pop() {
        let Some((dirs, files)) = list_dir(&dir, ".jsonl") else { continue };
        for name in files.iter() {
            let full = node_join(&dir, name);
            let Ok(meta) = fs::metadata(&full) else { continue };
            let mtime_ms = mtime_ms_of(&meta);
            if clock.ms - mtime_ms > max_age_ms {
                continue;
            }
            let Some(parsed) = codex_parsed(&full, Some(meta.clone())) else { continue };
            if let Some(parent_id) = &parsed.parent_id {
                if clock.ms - mtime_ms < 60_000.0 && !parsed.last_is_task_complete {
                    children.push((
                        format!("codex-{parent_id}"),
                        RealSub {
                            key: parsed.session_id.clone(),
                            name: parsed.nickname.clone().unwrap_or_else(|| "Sub-Agent".to_string()),
                            model: parsed.model.clone(),
                        },
                    ));
                }
                continue;
            }
            let Some(session) = codex_session(&full, Some(meta), mtime_ms, clock) else { continue };
            if !include_ephemeral && is_ephemeral_temp_path(session.cwd.as_deref().unwrap_or("")) {
                continue;
            }
            candidates.push(session);
        }
        for name in dirs.iter() {
            stack.push(node_join(&dir, name));
        }
    }
    sort_recent_first(&mut candidates);
    candidates.truncate(slice_end(candidates.len(), max_sessions));
    children.sort_by(|a, b| a.1.key.cmp(&b.1.key));
    for (parent, sub) in children {
        if let Some(session) = candidates.iter_mut().find(|s| s.session_id == parent) {
            session.subagents.push(sub);
        }
    }
    candidates
}

/// Recently active top-level Codex rollouts.
/// Options: `codexSessionsDir`, `maxAgeMs` (45 min), `maxSessions` (4), `includeEphemeral` (false).
pub fn list_active_codex_sessions(options: &Value) -> Value {
    let clock = Clock::from_options(options);
    let sessions = list_codex(
        dir_option(options, "codexSessionsDir", &[".codex", "sessions"]),
        options.get("maxAgeMs").map(to_num).unwrap_or(45.0 * 60_000.0),
        options.get("maxSessions").map(to_num).unwrap_or(4.0),
        options.t("includeEphemeral"),
        &clock,
    );
    Value::Array(sessions.iter().map(|s| s.transcript_list_value(&clock)).collect())
}

// ───────────────────────────────────── store sync ─────────────────────────────────────

fn contains_ci(haystack: &str, needle: &str) -> bool {
    haystack.to_ascii_lowercase().contains(needle)
}

/// `(state.agents || []).find((a) => a.id === id)`.
fn find_agent_idx(state: &Value, id: Option<&Value>) -> Option<usize> {
    state.arr("agents").iter().position(|a| a.is_object() && a.get("id") == id)
}

fn value_or_empty(v: &Value) -> String {
    first_truthy_str(&[v])
}

fn match_session_to_track(state: &Value, session: &Session) -> Option<usize> {
    let tracks = state.arr("tracks");
    let active: Vec<usize> = (0..tracks.len())
        .filter(|&i| tracks[i].at("status").as_str() != Some("superseded"))
        .collect();
    if active.is_empty() {
        return None;
    }
    let owner_of = |tr: &Value| -> &Value {
        match find_agent_idx(state, tr.get("ownerAgentId")) {
            Some(i) => &state.arr("agents")[i],
            None => &crate::util::NULL,
        }
    };
    let sid = session.session_id.as_str();

    // 1. Exact sessionId match on track or owner master
    let by_sid = active.iter().copied().find(|&i| {
        let tr = &tracks[i];
        if tr.t("sessionId") && tr.at("sessionId").as_str() == Some(sid) {
            return true;
        }
        let owner = owner_of(tr);
        owner.t("sessionId") && owner.at("sessionId").as_str() == Some(sid)
    });
    if by_sid.is_some() {
        return by_sid;
    }

    // 2. Match by exact cwd (prefer matching provider + most recently updated)
    if let Some(session_cwd) = session.cwd.as_deref().filter(|c| !c.is_empty()) {
        let s_cwd = session_cwd.trim_end_matches('/');
        let mut best: Option<(usize, f64)> = None;
        for &i in &active {
            let tr = &tracks[i];
            let owner = owner_of(tr);
            let t_cwd_raw = first_truthy_str(&[tr.at("cwd"), owner.at("cwd")]);
            let t_cwd = t_cwd_raw.trim_end_matches('/');
            if t_cwd.is_empty() || t_cwd != s_cwd || tr.t("sessionId") {
                continue;
            }
            let matches_provider = match session.provider {
                "claude" => contains_ci(
                    &format!("{} {}", value_or_empty(owner.at("name")), value_or_empty(tr.at("description"))),
                    "claude",
                ),
                "codex" => {
                    let hay = format!(
                        "{} {} {}",
                        value_or_empty(owner.at("name")),
                        value_or_empty(owner.at("model")),
                        value_or_empty(tr.at("description"))
                    );
                    contains_ci(&hay, "codex") || contains_ci(&hay, "gpt")
                }
                _ => true,
            };
            if !matches_provider {
                continue;
            }
            let updated = date_parse(tr.at("updatedAt"));
            let key = if updated.is_nan() { f64::NEG_INFINITY } else { updated };
            // Stable "most recent first": a later candidate only wins when strictly newer.
            if best.map(|(_, best_key)| key > best_key).unwrap_or(true) {
                best = Some((i, key));
            }
        }
        if let Some((i, _)) = best {
            return Some(i);
        }
    }

    // 3. Fallback: if only one unbound Claude track exists and this is the top Claude session, bind it cleanly
    if session.provider == "claude" {
        let unbound: Vec<usize> = active
            .iter()
            .copied()
            .filter(|&i| {
                let tr = &tracks[i];
                if tr.t("sessionId") {
                    return false;
                }
                let owner = owner_of(tr);
                contains_ci(
                    &format!("{} {}", value_or_empty(owner.at("name")), value_or_empty(tr.at("description"))),
                    "claude",
                )
            })
            .collect();
        if unbound.len() == 1 {
            return Some(unbound[0]);
        }
    }

    None
}

fn build_master_display_name(session: &Session) -> String {
    let name = session.name.as_deref().filter(|n| !n.is_empty());
    match session.provider {
        "antigravity" => "Antigravity".to_string(),
        "codex" => {
            let suffix = name.map(|n| clean_short_title(n, "", 14)).unwrap_or_default();
            if suffix.is_empty() {
                "Codex".to_string()
            } else {
                format!("Codex · {suffix}")
            }
        }
        _ => {
            let suffix = match name {
                Some(n) => clean_short_title(n, "", 14),
                None => match session.cwd.as_deref().filter(|c| !c.is_empty()) {
                    Some(cwd) => clean_short_title(&node_basename(cwd, None), "", 14),
                    None => String::new(),
                },
            };
            if suffix.is_empty() {
                "Claude Code".to_string()
            } else {
                format!("Claude · {suffix}")
            }
        }
    }
}

/// Makes sure a milestone and an epic exist; returns the first epic's `id`.
fn ensure_milestone_and_epic(state: &mut Value) -> Option<Value> {
    if !state.t("milestones") {
        state.set("milestones", json!([]));
    }
    if !state.t("epics") {
        state.set("epics", json!([]));
    }
    if !state.arr("milestones").first().map(truthy).unwrap_or(false) {
        state.arr_mut("milestones").push(json!({
            "id": "ms-auto",
            "code": "M1",
            "title": crate::util::tr("自动同步主线", "Auto-synced work"),
            "order": 1,
            "status": "active",
        }));
    }
    if !state.arr("epics").first().map(truthy).unwrap_or(false) {
        let ms_id = state.arr("milestones").first().and_then(|ms| ms.get("id")).cloned();
        let mut epic = Map::new();
        epic.insert("id".into(), "epic-auto".into());
        if let Some(ms_id) = ms_id {
            epic.insert("milestoneId".into(), ms_id);
        }
        epic.insert("code".into(), "E1".into());
        epic.insert("title".into(), crate::util::tr("多端并发会话", "Concurrent sessions").into());
        epic.insert("order".into(), 1.into());
        state.arr_mut("epics").push(Value::Object(epic));
    }
    state.arr("epics").first().and_then(|e| e.get("id")).cloned()
}

fn sync_steps_onto_track(
    state: &mut Value,
    track_idx: usize,
    owner_id: Option<Value>,
    steps: &[Step],
    session_busy: bool,
    clock: &Clock,
) -> bool {
    if steps.is_empty() {
        return false;
    }
    let track_id: Option<Value> = state.arr("tracks").get(track_idx).and_then(|t| t.get("id")).cloned();
    if !state.t("tasks") {
        state.set("tasks", json!([]));
    }
    {
        let mut existing: Vec<&Value> = state
            .arr("tasks")
            .iter()
            .filter(|t| t.get("trackId") == track_id.as_ref() && t.at("status").as_str() != Some("cancelled"))
            .collect();
        existing.sort_by(|a, b| a.n("order").total_cmp(&b.n("order")));
        let next_signature =
            steps.iter().map(|s| format!("{}|{}", s.title, s.status)).collect::<Vec<_>>().join("\n");
        let prev_signature = existing
            .iter()
            .map(|t| format!("{}|{}", js_tpl(t.get("title")), js_tpl(t.get("status"))))
            .collect::<Vec<_>>()
            .join("\n");
        if next_signature == prev_signature && existing.len() == steps.len() {
            return false;
        }
    }

    // Replace passive tasks cleanly while preserving track ID & order
    let ts = clock.iso();
    let id_tail = track_id.as_ref().map(js_str).unwrap_or_default();
    let id_tail = u16_suffix(&id_tail, 8).to_string();
    let tasks = state.arr_mut("tasks");
    tasks.retain(|t| t.get("trackId") != track_id.as_ref());
    for (idx, st) in steps.iter().enumerate() {
        let progress = if st.status == "done" { 100 } else { 0 };
        let mut task = Map::new();
        task.insert("id".into(), format!("task-auto-{}-{}", id_tail, idx + 1).into());
        if let Some(track_id) = &track_id {
            task.insert("trackId".into(), track_id.clone());
        }
        task.insert("title".into(), st.title.clone().into());
        task.insert("detail".into(), st.title.clone().into());
        task.insert("status".into(), st.status.into());
        task.insert("progress".into(), progress.into());
        if let Some(owner_id) = &owner_id {
            task.insert("assignedAgentId".into(), owner_id.clone());
        }
        task.insert("order".into(), (idx + 1).into());
        task.insert("createdAt".into(), ts.clone().into());
        task.insert("updatedAt".into(), ts.clone().into());
        if st.status == "running" {
            task.insert("startedAt".into(), ts.clone().into());
        }
        if st.status == "done" {
            task.insert("completedAt".into(), ts.clone().into());
        }
        tasks.push(Value::Object(task));
    }

    let all_done = steps.iter().all(|s| s.status == "done");
    let has_blocked = steps.iter().any(|s| s.status == "blocked");
    let status = if has_blocked {
        "needs_input"
    } else if all_done && !session_busy {
        "done"
    } else {
        "running"
    };
    if let Some(track) = state.arr_mut("tracks").get_mut(track_idx) {
        track.set("status", status);
        track.set("updatedAt", ts);
    }
    true
}

/// Mirrors a session's running sub-agents onto the board: each becomes a `sub` agent under the
/// session's master carrying the model its log names; one that is no longer running is closed.
fn sync_real_subagents(
    state: &mut Value,
    session: &Session,
    owner_id: &Value,
    track_id: &Value,
    clock: &Clock,
) -> bool {
    let sid = session.session_id.as_str();
    let mut changed = false;
    let agent_id_of = |sub: &RealSub| format!("agent-real-{}-{}", session.provider, alnum_tail(&sub.key, 32));
    let running: Vec<String> = session.subagents.iter().map(agent_id_of).collect();

    for agent in state.arr_mut("agents").iter_mut() {
        if agent.at("realSubOf").as_str() != Some(sid) || agent.s("lifecycle") == "closed" {
            continue;
        }
        if !running.iter().any(|id| agent.at("id").as_str() == Some(id)) {
            agent.set("lifecycle", "closed");
            agent.set("status", "idle");
            changed = true;
        }
    }

    for (sub, id) in session.subagents.iter().zip(&running) {
        let fallback = session.model.clone().unwrap_or_default();
        let model = sub.model.clone().unwrap_or(fallback);
        match state.arr("agents").iter().position(|a| a.at("id").as_str() == Some(id)) {
            Some(i) => {
                let agent = &mut state.arr_mut("agents")[i];
                for (key, want) in [("model", model.as_str()), ("status", "working"), ("lifecycle", "active")] {
                    if agent.at(key).as_str() != Some(want) {
                        agent.set(key, want);
                        changed = true;
                    }
                }
            }
            None => {
                let mut agent = Map::new();
                agent.insert("id".into(), id.clone().into());
                agent.insert("name".into(), sub.name.clone().into());
                agent.insert("role".into(), "sub".into());
                agent.insert("title".into(), crate::util::tr("子代理 · 自动发现", "Sub-agent · auto-detected").into());
                agent.insert("model".into(), model.into());
                agent.insert("tier".into(), "balanced".into());
                agent.insert("status".into(), "working".into());
                agent.insert("avatarColor".into(), "#10b981".into());
                agent.insert("ownerMasterId".into(), owner_id.clone());
                agent.insert("reportsToAgentId".into(), owner_id.clone());
                agent.insert("lifecycle".into(), "active".into());
                agent.insert("lastActiveTrackId".into(), track_id.clone());
                agent.insert("realSubOf".into(), sid.into());
                agent.insert("autoSynced".into(), true.into());
                agent.insert("createdAt".into(), clock.iso().into());
                state.arr_mut("agents").push(Value::Object(agent));
                changed = true;
            }
        }
    }
    changed
}

fn alnum_tail(s: &str, n: usize) -> String {
    let all: Vec<char> = s.chars().filter(char::is_ascii_alphanumeric).collect();
    all[all.len().saturating_sub(n)..].iter().collect()
}

fn alnum_prefix(s: &str, n: usize) -> String {
    s.chars().filter(char::is_ascii_alphanumeric).take(n).collect()
}

/// The short id a session's agent and task are named after. Codex ids start with the time, so
/// two sessions opened close together share the first ten characters: then the whole id is used,
/// so each session keeps its own bookmark.
fn auto_short_id(state: &Value, sid: &str) -> String {
    let short = alnum_prefix(sid, 10);
    let taken_by_other = |key: &str, id: String| {
        state.arr(key).iter().any(|x| x.at("id").as_str() == Some(id.as_str()) && x.at("sessionId").as_str() != Some(sid))
    };
    let provider_taken = state.arr("agents").iter().any(|a| {
        a.s("id").starts_with("agent-auto-")
            && a.s("id").ends_with(&format!("-{short}"))
            && a.at("sessionId").as_str() != Some(sid)
    });
    if provider_taken || taken_by_other("tracks", format!("track-auto-{short}")) {
        alnum_prefix(sid, usize::MAX)
    } else {
        short
    }
}

/// Older versions named a session's agent and task after the first ten characters of its id, and
/// two Codex sessions opened close together could end up with the same name: the rail then drew
/// one session several times and lost the other. Give each such session back its own name.
fn split_colliding_auto_ids(state: &mut Value) -> bool {
    let mut changed = false;
    for (key, prefix) in [("agents", "agent-auto-"), ("tracks", "track-auto-")] {
        let mut first_sid: HashMap<String, String> = HashMap::new();
        let mut renames: Vec<(usize, String, String, String)> = Vec::new();
        for (i, x) in state.arr(key).iter().enumerate() {
            let id = x.s("id");
            let Some(sid) = x.at("sessionId").as_str() else { continue };
            if !id.starts_with(prefix) || sid.is_empty() {
                continue;
            }
            match first_sid.get(id) {
                None => {
                    first_sid.insert(id.to_string(), sid.to_string());
                }
                Some(first) if first != sid => {
                    let full = alnum_prefix(sid, usize::MAX);
                    let new_id = match id.rsplit_once('-') {
                        Some((head, _)) => format!("{head}-{full}"),
                        None => format!("{id}-{full}"),
                    };
                    renames.push((i, id.to_string(), new_id, sid.to_string()));
                }
                _ => {}
            }
        }
        for (i, old, new_id, sid) in renames {
            state.arr_mut(key)[i].set("id", new_id.clone());
            if key == "agents" {
                for t in state.arr_mut("tracks").iter_mut() {
                    if t.at("sessionId").as_str() == Some(sid.as_str()) && t.s("ownerAgentId") == old {
                        t.set("ownerAgentId", new_id.clone());
                    }
                }
            } else {
                let full = alnum_prefix(&sid, usize::MAX);
                state.arr_mut(key)[i].set("lineageId", format!("lineage-auto-{full}"));
                // Its steps get rebuilt under the new name on the next pass.
                let msgs_sid = sid.clone();
                for m in state.arr_mut("masterMessages").iter_mut() {
                    if m.at("sessionId").as_str() == Some(msgs_sid.as_str()) && m.s("relatedTrackId") == old {
                        m.set("relatedTrackId", new_id.clone());
                    }
                }
            }
            changed = true;
        }
    }
    changed
}

/// Scopes a synced message to its session. Older versions used the first eight characters only,
/// which every Codex session shares ("codex-01"): such ids still count, for their own session.
fn scoped_message_id(sid: &str, ext: &str) -> String {
    format!("{sid}:{ext}")
}
fn legacy_scoped_message_id(sid: &str, ext: &str) -> String {
    format!("{}:{}", u16_prefix(sid, 8), ext)
}

/// Creates the master agent (if needed), the track and its first steps for a session nobody
/// registered through MCP. Returns the new track's index.
fn auto_upsert_passive_track(state: &mut Value, session: &Session, clock: &Clock) -> Option<usize> {
    // Only auto-create tracks for genuinely interactive or live sessions
    if session.provider == "claude" && !session.alive {
        return None;
    }
    if session.provider == "claude"
        && matches!(session.kind.as_deref(), Some(kind) if !kind.is_empty() && kind != "interactive")
    {
        return None;
    }

    for key in ["agents", "tracks", "tasks"] {
        if !state.t(key) {
            state.set(key, json!([]));
        }
    }

    let ts = clock.iso();
    let sid = session.session_id.as_str();
    let desired_name = build_master_display_name(session);
    let desired_model = match session.model.as_deref().filter(|m| !m.is_empty()) {
        Some(m) => m.to_string(),
        None => match session.provider {
            "antigravity" => "gemini-4-neon-high",
            "codex" => "gpt-5.4-codex",
            _ => "claude-opus-4-6",
        }
        .to_string(),
    };
    let is_busy = session.is_busy();
    let cwd = session.cwd.as_deref().filter(|c| !c.is_empty());
    let short_id = auto_short_id(state, sid);

    let existing_master = state.arr("agents").iter().position(|a| {
        a.at("role").as_str() == Some("master") && a.t("sessionId") && a.at("sessionId").as_str() == Some(sid)
    });
    let master_id: Option<Value> = match existing_master {
        Some(i) => state.arr("agents")[i].get("id").cloned(),
        None => {
            let (color, label) = match session.provider {
                "antigravity" => ("#10b981", "Antigravity"),
                "codex" => ("#3b82f6", "Codex"),
                _ => ("#a855f7", "Claude"),
            };
            let id = format!("agent-auto-{}-{}", session.provider, short_id);
            let mut master = Map::new();
            master.insert("id".into(), id.clone().into());
            master.insert("name".into(), desired_name.clone().into());
            master.insert("role".into(), "master".into());
            master.insert("title".into(), crate::trf!("{label} 自动同步主控", "{label} · auto-synced main").into());
            master.insert("tier".into(), "architect".into());
            master.insert("model".into(), desired_model.into());
            master.insert("status".into(), if is_busy { "working" } else { "idle" }.into());
            master.insert("lifecycle".into(), "active".into());
            master.insert("sessionId".into(), sid.into());
            master.insert("sessionKey".into(), format!("auto:{sid}").into());
            if let Some(cwd) = cwd {
                master.insert("cwd".into(), cwd.into());
            }
            master.insert("avatarColor".into(), color.into());
            master.insert("autoSynced".into(), true.into());
            state.arr_mut("agents").push(Value::Object(master));
            Some(Value::String(id))
        }
    };

    let epic_id = ensure_milestone_and_epic(state);
    let next_code_num = state.arr("tracks").len() + 1;
    let title_raw = [session.title.as_deref(), session.name.as_deref()]
        .into_iter()
        .flatten()
        .find(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| match cwd {
            Some(cwd) => node_basename(cwd, None),
            None => desired_name.clone(),
        });
    let track_title = clean_short_title(&title_raw, &desired_name, 34);
    let stamp = if session.updated_at.is_empty() { ts.clone() } else { session.updated_at.clone() };

    let mut track = Map::new();
    track.insert("id".into(), format!("track-auto-{short_id}").into());
    if let Some(epic_id) = epic_id {
        track.insert("epicId".into(), epic_id);
    }
    track.insert("lineageId".into(), format!("lineage-auto-{short_id}").into());
    track.insert("version".into(), 1.into());
    track.insert("code".into(), format!("T{next_code_num}").into());
    track.insert("title".into(), track_title.clone().into());
    track.insert(
        "description".into(),
        crate::trf!("自动发现的 {} 实时会话（无需手动调用 MCP）", "Live {} session, detected automatically (no MCP call needed)", session.provider).into(),
    );
    track.insert("status".into(), "running".into());
    if let Some(master_id) = &master_id {
        track.insert("ownerAgentId".into(), master_id.clone());
    }
    track.insert("sessionId".into(), sid.into());
    track.insert("sessionKey".into(), format!("auto:{sid}").into());
    if let Some(cwd) = cwd {
        track.insert("cwd".into(), cwd.into());
    }
    track.insert("autoSynced".into(), true.into());
    track.insert("createdAt".into(), stamp.clone().into());
    track.insert("updatedAt".into(), stamp.into());
    track.insert("logs".into(), json!([]));
    state.arr_mut("tracks").push(Value::Object(track));
    let track_idx = state.arr("tracks").len() - 1;

    // A session that never listed a plan gets none: the board says so instead of inventing one.
    sync_steps_onto_track(state, track_idx, master_id, &session.steps, is_busy, clock);

    Some(track_idx)
}

/// Hash of the serialised state (no intermediate string).
fn state_fingerprint(state: &Value) -> u64 {
    use std::hash::Hasher;
    struct HashWriter(std::collections::hash_map::DefaultHasher);
    impl std::io::Write for HashWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.write(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut writer = HashWriter(std::collections::hash_map::DefaultHasher::new());
    let _ = serde_json::to_writer(&mut writer, state);
    writer.0.finish()
}

fn json_or_null(v: &Value) -> String {
    if truthy(v) {
        v.to_string()
    } else {
        "null".to_string()
    }
}

/// `options` is the JS options object (test overrides for home/session directories etc.).
///
/// Keys: `sessionsDir`, `projectsDir`, `maxSessions`, `includeEphemeral` (Claude);
/// `brainDir`, `includeAntigravity`; `codexSessionsDir`, `includeCodex`; `maxAgeMs`;
/// `autoCreateTracks`. Extras: `nowMs`, `homeDir`.
/// One session, one live state. When a session has moved on to another task on the board, its
/// older tasks stop speaking for it: they get its live state instead of an old snapshot, and an
/// old "running" / "等你验收" / "等你回复" that the session has since left behind is closed, so
/// it cannot keep a bookmark busy or waiting on you.
fn settle_older_tracks(state: &mut Value, sid: &str, current: usize, live: &Value) -> bool {
    let current_at = {
        let t = &state.arr("tracks")[current];
        t.opt_s("updatedAt").or_else(|| t.opt_s("createdAt")).unwrap_or("").to_string()
    };
    let mut changed = false;
    let mut closed: Vec<String> = Vec::new();
    for (i, track) in state.arr_mut("tracks").iter_mut().enumerate() {
        let same = track.s("sessionId") == sid || track.at("harnessSession").s("sessionId") == sid;
        if i == current || !same {
            continue;
        }
        if track.at("harnessSession") != live {
            track.set("harnessSession", live.clone());
            changed = true;
        }
        let at = track.opt_s("updatedAt").or_else(|| track.opt_s("createdAt")).unwrap_or("").to_string();
        let left_behind = !current_at.is_empty() && at.as_str() < current_at.as_str();
        if left_behind && matches!(track.s("status"), "running" | "review_ready" | "needs_input") {
            track.set("status", "done");
            if let Some(o) = track.as_object_mut() {
                o.remove("pendingPrompt");
            }
            closed.push(track.s("id").to_string());
            changed = true;
        }
    }
    // A master still shown as waiting on you only because of an old task: let it go.
    let waiting: HashSet<String> = state
        .arr("tracks")
        .iter()
        .filter(|t| matches!(t.s("status"), "review_ready" | "needs_input"))
        .filter_map(|t| t.opt_s("ownerAgentId").map(str::to_string))
        .collect();
    for agent in state.arr_mut("agents").iter_mut() {
        if matches!(agent.s("status"), "reviewing" | "waiting_human")
            && agent.s("role") == "master"
            && !waiting.contains(agent.s("id"))
            && (agent.s("sessionId") == sid)
        {
            agent.set("status", "idle");
            changed = true;
        }
    }
    if !closed.is_empty() {
        for task in state.arr_mut("tasks").iter_mut() {
            if closed.iter().any(|id| task.s("trackId") == id) && matches!(task.s("status"), "running" | "blocked") {
                task.set("status", "pending");
            }
        }
    }
    changed
}

/// The logs behind the sessions on the board, refreshed by every sync.
fn watched_logs() -> &'static Mutex<Vec<PathBuf>> {
    static C: OnceLock<Mutex<Vec<PathBuf>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(Vec::new()))
}

/// Changes whenever a shown session writes something or a new one appears. Only looks at file
/// dates and sizes, so it can run several times a second.
pub fn activity_stamp() -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let mut look = |p: &Path| {
        if let Ok(m) = fs::metadata(p) {
            (m.modified().ok(), m.len()).hash(&mut h);
        }
    };
    let home = crate::util::home_dir();
    // Claude's own registry: which sessions run, and whether each is busy.
    let registry = home.join(".claude/sessions");
    look(&registry);
    for e in fs::read_dir(&registry).into_iter().flatten().flatten() {
        look(&e.path());
    }
    look(&home.join(".gemini/antigravity/brain"));
    // Codex files new conversations under year/month/day: follow the newest of each.
    let mut dir = home.join(".codex/sessions");
    for _ in 0..3 {
        let newest = fs::read_dir(&dir).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_dir()).max();
        let Some(next) = newest else { break };
        dir = next;
    }
    look(&dir);
    for p in lock(watched_logs()).iter() {
        look(p);
    }
    h.finish()
}

pub fn sync_harness_session_into_store(store: &mut Store, options: &Value) -> Value {
    let clock = Clock::from_options(options);
    let custom_claude_only = (options.t("sessionsDir") || options.t("projectsDir"))
        && !options.t("brainDir")
        && !options.t("codexSessionsDir");
    let auto_create_tracks = match options.get("autoCreateTracks") {
        Some(v) => truthy(v),
        None => !custom_claude_only,
    };

    let mut listed = list_claude(options, &clock, true);
    listed.extend(just_closed_claude(&store.state, &listed, options, &clock));
    let claude_sessions: Vec<Session> = listed
        .into_iter()
        .map(|mut s| {
            let tail = match &s.jsonl_path {
                Some(path) => claude_tail(path),
                None => Arc::new(ClaudeTail::default()),
            };
            s.model = tail.plan.model.clone();
            s.steps = tail.plan.steps.clone();
            s.question = tail.question.clone();
            s.next_step = tail.next_step.clone();
            s.activity = tail.activity.clone();
            s.files = tail.files.clone();
            if let Some(path) = s.jsonl_path.as_deref().filter(|_| s.alive) {
                s.subagents = claude_running_subagents(path, &clock);
            }
            // Kept as its name, so it stays after the run ends and leaves Claude's own list.
            if s.background && s.name.is_none() && !tail.plan.last_user_prompt.is_empty() {
                s.name = Some(clean_short_title(&asked_title(&tail.plan.last_user_prompt, s.asker), "", 60));
            }
            s.title = Some(match s.name.as_deref().filter(|n| !n.is_empty()) {
                Some(name) => name.to_string(),
                None => {
                    let fallback = match s.cwd.as_deref().filter(|c| !c.is_empty()) {
                        Some(cwd) => node_basename(cwd, None),
                        None => crate::util::tr("Claude 会话", "Claude session").to_string(),
                    };
                    clean_short_title(&asked_title(&tail.plan.last_user_prompt, None), &fallback, 34)
                }
            });
            s
        })
        .collect();

    let max_age_ms = if options.t("maxAgeMs") { to_num(options.at("maxAgeMs")) } else { 45.0 * 60_000.0 };
    let truthy_dir = |key: &str, default_parts: &[&str]| -> Option<String> {
        if options.t(key) {
            options.at(key).as_str().map(str::to_string)
        } else {
            let mut p = home_base(options);
            for part in default_parts {
                p = node_join(&p, part);
            }
            Some(p)
        }
    };

    let agy_sessions = if options.get("includeAntigravity") == Some(&Value::Bool(false)) || custom_claude_only {
        Vec::new()
    } else {
        list_agy(truthy_dir("brainDir", &[".gemini", "antigravity", "brain"]), max_age_ms, 4.0, &clock)
    };

    // What a running Antigravity conversation is waiting on, from the app's own local service.
    let mut agy_sessions = agy_sessions;
    if !options.t("brainDir") && agy_sessions.iter().any(|s| s.alive) {
        let live = antigravity_live(&home_base(options));
        for s in agy_sessions.iter_mut().filter(|s| s.alive) {
            if let Some((q, a, doing)) = s.raw_conversation_id.as_ref().and_then(|id| live.get(id)) {
                s.question = q.clone();
                s.approval = a.clone();
                if doing.is_object() {
                    s.activity = doing.clone();
                    s.status = "busy".to_string();
                }
            }
        }
    }

    if !options.t("brainDir") {
        let known = lock(agy_folders());
        for s in agy_sessions.iter_mut().filter(|s| s.cwd.is_none()) {
            s.cwd = s.raw_conversation_id.as_ref().and_then(|id| known.get(id)).cloned();
        }
    }

    let codex_sessions = if options.get("includeCodex") == Some(&Value::Bool(false)) || custom_claude_only {
        Vec::new()
    } else {
        list_codex(
            truthy_dir("codexSessionsDir", &[".codex", "sessions"]),
            max_age_ms,
            4.0,
            options.t("includeEphemeral"),
            &clock,
        )
    };

    let mut sessions: Vec<Session> = agy_sessions;
    sessions.extend(claude_sessions);
    sessions.extend(codex_sessions);
    *lock(watched_logs()) = sessions.iter().filter_map(|s| s.jsonl_path.as_ref().map(PathBuf::from)).collect();
    prune_caches(false);
    if sessions.is_empty() {
        return json!({ "synced": false, "changed": false, "count": 0 });
    }

    let before = state_fingerprint(&store.state);
    let state = &mut store.state;
    if !state.is_object() {
        *state = json!({});
    }
    let prev_sessions_json = if state.t("harnessSessions") {
        state.at("harnessSessions").to_string()
    } else {
        "[]".to_string()
    };
    // A team member's request goes to its lead first (see team.rs).
    for s in sessions.iter_mut().filter(|s| s.approval.s("id").starts_with("agy:")) {
        let input = json!({ "command": s.approval.s("fullDetail"), "TargetFile": s.approval.s("fullDetail"), "mcp": s.approval.s("mcp") });
        let id = s.approval.s("id").to_string();
        let held = crate::team::take_approval(state, &id, &s.session_id, s.approval.s("tool"), &input, s.approval.s("detail"));
        if let Some(a) = s.approval.as_object_mut() {
            a.remove("fullDetail");
            a.remove("mcp");
        }
        if held {
            s.approval = Value::Null;
        }
    }
    let next_sessions: Vec<Value> = sessions.iter().map(Session::public_value).collect();
    let next_sessions_value = Value::Array(next_sessions.clone());

    let mut changed = prev_sessions_json != next_sessions_value.to_string();
    state.set("harnessSessions", next_sessions_value);
    if split_colliding_auto_ids(state) {
        changed = true;
    }
    let primary = next_sessions
        .iter()
        .find(|s| s.at("provider").as_str() == Some("claude"))
        .or_else(|| next_sessions.first())
        .cloned()
        .unwrap_or(Value::Null);
    state.set("harnessSession", primary);
    if !state.t("masterMessages") {
        state.set("masterMessages", json!([]));
    }

    let mut existing_ext_ids: HashSet<String> = state
        .arr("masterMessages")
        .iter()
        .map(|m| m.at("externalId"))
        .filter(|v| truthy(v))
        .map(js_str)
        .collect();

    // A sub-agent whose parent session is no longer listed cannot still be running.
    for agent in state.arr_mut("agents").iter_mut() {
        let orphaned = match agent.at("realSubOf").as_str() {
            Some(parent) => !sessions.iter().any(|s| s.session_id == parent),
            None => false,
        };
        if orphaned && agent.s("lifecycle") != "closed" {
            agent.set("lifecycle", "closed");
            agent.set("status", "idle");
            changed = true;
        }
    }

    for (session_idx, session) in sessions.iter().enumerate() {
        let sid = session.session_id.as_str();
        let mut matched = match_session_to_track(state, session);
        if matched.is_none() && auto_create_tracks {
            matched = auto_upsert_passive_track(state, session, &clock);
            if matched.is_some() {
                changed = true;
            }
        }

        let public_session = session.public_value();

        if let Some(ti) = matched {
            let public_json = public_session.to_string();
            let (owner_id, auto_synced, track_title) = {
                let track = &mut state.arr_mut("tracks")[ti];
                if json_or_null(track.at("harnessSession")) != public_json {
                    track.set("harnessSession", public_session.clone());
                    changed = true;
                }
                if !track.t("sessionId") {
                    track.set("sessionId", sid);
                    changed = true;
                }
                (track.get("ownerAgentId").cloned(), track.t("autoSynced"), track.get("title").cloned())
            };
            if settle_older_tracks(state, sid, ti, &public_session) {
                changed = true;
            }
            let is_busy = session.is_busy();
            if let Some(ai) = find_agent_idx(state, owner_id.as_ref()) {
                let owner = &mut state.arr_mut("agents")[ai];
                if !owner.t("sessionId") {
                    owner.set("sessionId", sid);
                    changed = true;
                }
                let owner_auto = owner.t("autoSynced");
                // The log is the truth for whichever master runs this very session, whether it
                // was auto-discovered or registered itself with a model name of its own.
                let owns_session = owner.at("sessionId").as_str() == Some(sid);
                if let Some(model) = session.model.as_deref().filter(|m| !m.is_empty()) {
                    if (owner_auto || owns_session) && owner.at("model").as_str() != Some(model) {
                        owner.set("model", model);
                        changed = true;
                    }
                }
                if !session.updated_at.is_empty()
                    && owner.at("lastActivityAt").as_str() != Some(session.updated_at.as_str())
                {
                    owner.set("lastActivityAt", session.updated_at.as_str());
                    changed = true;
                }
                let files = Value::Array(session.files.clone());
                if owner.at("sessionFiles") != &files {
                    if session.files.is_empty() {
                        if let Some(o) = owner.as_object_mut() {
                            o.remove("sessionFiles");
                        }
                    } else {
                        owner.set("sessionFiles", files);
                    }
                    changed = true;
                }
                // Only while it works: an idle session is doing nothing.
                let activity = if session.status == "idle" { Value::Null } else { session.activity.clone() };
                if owner.at("activity") != &activity {
                    if activity.is_null() {
                        if let Some(o) = owner.as_object_mut() {
                            o.remove("activity");
                        }
                    } else {
                        owner.set("activity", activity);
                    }
                    changed = true;
                }
                if owner.at("nextStep") != &session.next_step {
                    if session.next_step.is_null() {
                        if let Some(o) = owner.as_object_mut() {
                            o.remove("nextStep");
                        }
                    } else {
                        owner.set("nextStep", session.next_step.clone());
                    }
                    changed = true;
                }
                // A request waiting on the board (it carries an id) is kept by permissions.rs.
                let from_board = owner.at("pendingApproval").t("id") && !owner.at("pendingApproval").s("id").starts_with("agy:");
                if !from_board && owner.at("pendingApproval") != &session.approval {
                    if session.approval.is_null() {
                        if let Some(o) = owner.as_object_mut() {
                            o.remove("pendingApproval");
                        }
                    } else {
                        owner.set("pendingApproval", session.approval.clone());
                    }
                    changed = true;
                }
                if owner.at("pendingQuestion") != &session.question {
                    if session.question.is_null() {
                        if let Some(o) = owner.as_object_mut() {
                            o.remove("pendingQuestion");
                        }
                    } else {
                        owner.set("pendingQuestion", session.question.clone());
                    }
                    changed = true;
                }
                if owner_auto {
                    let next_status = if is_busy { "working" } else { "idle" };
                    if owner.at("status").as_str() != Some(next_status) {
                        owner.set("status", next_status);
                        changed = true;
                    }
                }
            }

            if let Some(owner_id) = owner_id.as_ref().filter(|id| truthy(id)) {
                let track_id = state.arr("tracks")[ti].get("id").cloned().unwrap_or(Value::Null);
                if sync_real_subagents(state, session, owner_id, &track_id, &clock) {
                    changed = true;
                }
            }

            // Continuously sync live steps for auto-discovered tracks
            if auto_synced {
                let current_title = track_title.as_ref().map(value_or_empty).unwrap_or_default();
                let raw_title = [session.title.as_deref(), session.name.as_deref()]
                    .into_iter()
                    .flatten()
                    .find(|s| !s.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| current_title.clone());
                let next_title = clean_short_title(&raw_title, &current_title, 34);
                if !next_title.is_empty()
                    && track_title.as_ref().and_then(Value::as_str) != Some(next_title.as_str())
                {
                    state.arr_mut("tracks")[ti].set("title", next_title);
                    changed = true;
                }
                if !session.steps.is_empty() {
                    if sync_steps_onto_track(state, ti, owner_id.clone(), &session.steps, is_busy, &clock) {
                        changed = true;
                    }
                } else {
                    let desired = "running";
                    let track = &mut state.arr_mut("tracks")[ti];
                    if track.at("status").as_str() != Some(desired) {
                        track.set("status", desired);
                        changed = true;
                    }
                }
            }
        }

        // Sync conclusion messages into matched track (or top Claude session when workspace has <=1 track)
        let should_sync_msgs = matched.is_some() || (state.arr("tracks").len() <= 1 && session_idx == 0);
        if !should_sync_msgs {
            continue;
        }

        let extracted: Vec<Msg> = if session.provider == "claude" {
            match &session.jsonl_path {
                Some(path) => conclusion_messages(path, 12),
                None => Vec::new(),
            }
        } else {
            session.messages.clone()
        };
        let matched_track_id: Option<Value> =
            matched.and_then(|ti| state.arr("tracks")[ti].get("id").cloned());

        // Of this session's synced replies, keep only the last of each round (the session went
        // on working after the others), and drop tool echoes saved by older versions.
        {
            let prefix = format!("{sid}:");
            let legacy_prefix = format!("{}:", u16_prefix(sid, 8));
            let mine = |m: &Value| {
                m.at("source").as_str() == Some("harness-sync")
                    && m.at("sessionId").as_str() == Some(sid)
                    && (m.s("externalId").starts_with(&prefix) || m.s("externalId").starts_with(&legacy_prefix))
            };
            let mut order: Vec<(f64, usize)> = state
                .arr("masterMessages")
                .iter()
                .enumerate()
                .filter(|(_, m)| mine(m))
                .map(|(i, m)| (date_parse(m.at("timestamp")), i))
                .collect();
            order.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
            let msgs = state.arr("masterMessages");
            let mut drop: HashSet<usize> = HashSet::new();
            let rewound: HashSet<String> = match &session.jsonl_path {
                Some(path) if session.provider == "claude" => {
                    claude_tail(path).rewound.iter().map(|id| scoped_message_id(sid, id)).collect()
                }
                _ => HashSet::new(),
            };
            let mut prev_reply: Option<usize> = None;
            for &(_, i) in &order {
                let m = &msgs[i];
                if rewound.contains(m.s("externalId")) {
                    drop.insert(i);
                    continue;
                }
                if m.at("role").as_str() == Some("user") {
                    if m.at("content").as_str().is_some_and(|c| re_claude_noise().is_match(c) || c.trim() == "Tool loaded.") {
                        drop.insert(i);
                        continue;
                    }
                    prev_reply = None;
                } else {
                    if let Some(p) = prev_reply {
                        drop.insert(p);
                    }
                    prev_reply = Some(i);
                }
            }
            if !drop.is_empty() {
                let dropped: HashSet<String> = drop.iter().map(|&i| msgs[i].s("externalId").to_string()).collect();
                let mut i = 0;
                state.arr_mut("masterMessages").retain(|_| {
                    let keep = !drop.contains(&i);
                    i += 1;
                    keep
                });
                existing_ext_ids.retain(|e| !dropped.contains(e));
                changed = true;
            }
        }
        for item in &extracted {
            let scoped_ext_id = scoped_message_id(sid, &item.external_id);
            let legacy_ext_id = legacy_scoped_message_id(sid, &item.external_id);
            let saved_here = |m: &Value| {
                let ext = m.s("externalId");
                ext == scoped_ext_id
                    || ((ext == legacy_ext_id || ext == item.external_id) && m.at("sessionId").as_str() == Some(sid))
            };
            let already = existing_ext_ids.contains(&scoped_ext_id)
                || ((existing_ext_ids.contains(&legacy_ext_id) || existing_ext_ids.contains(&item.external_id))
                    && state.arr("masterMessages").iter().any(|m| saved_here(m)));
            if already {
                // A reply saved while it was still being written, or cut by an older version:
                // keep the whole of it.
                if let Some(saved) = state.arr_mut("masterMessages").iter_mut().find(|m| saved_here(m)) {
                    let old = saved.s("content").to_string();
                    if u16_len(&item.content) > u16_len(&old) && item.content.starts_with(js_trim(&old)) {
                        saved.set("content", item.content.clone());
                        changed = true;
                    }
                }
                continue;
            }
            let timestamp = item.timestamp_value(&clock);
            let parsed_ms = date_parse(&timestamp);
            let item_ms = if parsed_ms.is_nan() || parsed_ms == 0.0 { clock.ms } else { parsed_ms };
            let item_content = js_trim(&item.content);
            let dup_recent = state.arr("masterMessages").iter().any(|m| {
                if m.at("role").as_str() != Some(item.role) {
                    return false;
                }
                if matched.is_some() && m.get("relatedTrackId") != matched_track_id.as_ref() {
                    return false;
                }
                let Some(content) = m.at("content").as_str() else { return false };
                let content = js_trim(content);
                // A board message delivered through the session inbox may come back wrapped.
                let same = content == item_content
                    || (item.role == "user" && content.chars().count() >= 4 && item_content.contains(content));
                if !same {
                    return false;
                }
                let m_ms = date_parse(m.at("timestamp"));
                let m_ms = if m_ms.is_nan() { 0.0 } else { m_ms };
                (m_ms - item_ms).abs() <= 120_000.0
            });
            if dup_recent {
                continue;
            }

            let mut msg = Map::new();
            msg.insert("id".into(), uid("msg").into());
            msg.insert("externalId".into(), scoped_ext_id.clone().into());
            msg.insert("source".into(), "harness-sync".into());
            msg.insert("sessionId".into(), sid.into());
            if matched.is_some() {
                if let Some(track_id) = &matched_track_id {
                    msg.insert("relatedTrackId".into(), track_id.clone());
                }
            }
            msg.insert("role".into(), item.role.into());
            if let Some(kind) = item.kind {
                msg.insert("kind".into(), kind.into());
            }
            msg.insert("content".into(), item.content.clone().into());
            msg.insert("timestamp".into(), timestamp);
            state.arr_mut("masterMessages").push(Value::Object(msg));
            existing_ext_ids.insert(scoped_ext_id);
            changed = true;
        }
    }

    let active_session_ids: HashSet<&str> = sessions.iter().map(|s| s.session_id.as_str()).collect();
    let is_inactive = |item: &Value| {
        item.t("autoSynced")
            && item.t("sessionId")
            && !item.at("sessionId").as_str().map(|s| active_session_ids.contains(s)).unwrap_or(false)
    };
    if state.at("agents").is_array() {
        for agent in state.arr_mut("agents") {
            if is_inactive(agent) && agent.at("status").as_str() == Some("working") {
                agent.set("status", "idle");
                changed = true;
            }
            if is_inactive(agent) && agent.t("activity") {
                agent.del("activity");
                changed = true;
            }
        }
    }
    // The snapshot a task keeps of its session must not stay "busy" once that session is gone.
    for track in state.arr_mut("tracks") {
        let hs = track.at("harnessSession");
        let gone = hs.t("sessionId") && !active_session_ids.contains(hs.s("sessionId"));
        if gone && (hs.s("status") == "busy" || hs.t("alive")) {
            let mut hs = hs.clone();
            hs.set("status", "idle");
            hs.set("alive", false);
            track.set("harnessSession", hs);
            changed = true;
        }
    }

    trim_messages(state.arr_mut("masterMessages"));

    // Tighter than the JS: a tick whose writes all cancel out (e.g. two sessions taking turns
    // on one track's `harnessSession`) leaves the state byte-identical and is not broadcast.
    if changed && state_fingerprint(&store.state) == before {
        changed = false;
    }
    if changed {
        store.broadcast_state();
    }
    let mut result = Map::new();
    result.insert("synced".into(), true.into());
    result.insert("changed".into(), changed.into());
    result.insert("count".into(), next_sessions.len().into());
    result.insert("harnessSession".into(), store.state.at("harnessSession").clone());
    result.insert("harnessSessions".into(), store.state.at("harnessSessions").clone());
    Value::Object(result)
}

// ───────────────────────────────────── chat forwarding ─────────────────────────────────────

#[cfg(unix)]
fn is_executable_file(path: &str) -> bool {
    let Ok(c_path) = std::ffi::CString::new(path) else { return false };
    // SAFETY: `c_path` is a valid NUL-terminated string that outlives the call.
    let ok = unsafe { access(c_path.as_ptr(), 1) } == 0;
    ok && fs::metadata(path).map(|m| m.is_file()).unwrap_or(false)
}

#[cfg(not(unix))]
fn is_executable_file(path: &str) -> bool {
    fs::metadata(path).map(|m| m.is_file()).unwrap_or(false)
}

/// First executable `claude` on `PATH`, with `~/.local/bin` tried first when it is not listed.
pub(crate) fn find_claude_bin(home: &str) -> Option<String> {
    let path_var = std::env::var("PATH").unwrap_or_default();
    let mut dirs: Vec<String> = path_var.split(':').filter(|d| !d.is_empty()).map(str::to_string).collect();
    let local_bin = node_join(&node_join(home, ".local"), "bin");
    if !dirs.contains(&local_bin) {
        dirs.insert(0, local_bin);
    }
    dirs.iter().map(|dir| node_join(dir, "claude")).find(|full| is_executable_file(full))
}

struct PipeBuf {
    data: Mutex<Vec<u8>>,
    done: AtomicBool,
    overflow: AtomicBool,
}

fn drain_pipe(mut pipe: impl Read + Send + 'static) -> Arc<PipeBuf> {
    let shared = Arc::new(PipeBuf {
        data: Mutex::new(Vec::new()),
        done: AtomicBool::new(false),
        overflow: AtomicBool::new(false),
    });
    let sink = shared.clone();
    std::thread::spawn(move || {
        let mut chunk = [0u8; 8192];
        loop {
            match pipe.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let mut data = lock(&sink.data);
                    let room = FORWARD_MAX_BUFFER.saturating_sub(data.len());
                    data.extend_from_slice(&chunk[..n.min(room)]);
                    if n > room {
                        sink.overflow.store(true, Ordering::SeqCst);
                    }
                }
            }
        }
        sink.done.store(true, Ordering::SeqCst);
    });
    shared
}

fn terminate(child: &mut std::process::Child) {
    #[cfg(unix)]
    {
        // SAFETY: plain SIGTERM to a child we spawned and have not reaped yet.
        unsafe {
            kill(child.id() as i32, 15);
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if matches!(child.try_wait(), Ok(Some(_)) | Err(_)) {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    let _ = child.kill();
}

/// Whether a process's command line runs this Claude session.
fn command_runs_session(command: &str, sid: &str) -> bool {
    ["--session-id", "--resume"].iter().any(|flag| {
        command.contains(&format!("{flag}={sid}")) || command.contains(&format!("{flag} {sid}"))
    })
}

/// The running Claude processes that hold session `sid`, by their own records in
/// `sessions_dir` (`~/.claude/sessions/*.json`), each with the inbox it published. The desktop
/// app stopped putting the session id on the command line in 2.1.355, so this is the only place
/// that says which process a conversation is open in.
fn claude_holders(sessions_dir: &Path, sid: &str, runs_claude: &dyn Fn(i64) -> bool) -> Vec<Option<PathBuf>> {
    let Ok(entries) = fs::read_dir(sessions_dir) else { return Vec::new() };
    entries
        .flatten()
        .filter_map(|e| serde_json::from_str::<Value>(&fs::read_to_string(e.path()).ok()?).ok())
        .filter(|v| v.s("sessionId") == sid && pid_alive(v.at("pid")))
        // A record left by a crash may name a number some other program has since been given.
        .filter(|v| v.at("pid").as_i64().is_some_and(runs_claude))
        .map(|v| v.opt_s("messagingSocketPath").filter(|p| !p.is_empty()).map(PathBuf::from).filter(|p| p.exists()))
        .collect()
}

fn pid_runs_claude(pid: i64) -> bool {
    std::process::Command::new("/bin/ps")
        .args(["-o", "command=", "-p", &pid.to_string()])
        .output()
        .is_ok_and(|out| String::from_utf8_lossy(&out.stdout).to_ascii_lowercase().contains("claude"))
}

fn open_claude_holders(sid: &str) -> Vec<Option<PathBuf>> {
    if sid.is_empty() {
        return Vec::new();
    }
    claude_holders(&crate::util::home_dir().join(".claude/sessions"), sid, &pid_runs_claude)
}

/// The cross-session inbox (Unix socket, Claude Code 2.1.224+) of the running process that
/// holds Claude session `sid`, if there is one.
pub fn claude_inbox_socket(sid: &str) -> Option<PathBuf> {
    use std::os::unix::fs::MetadataExt;
    if let Some(path) = open_claude_holders(sid).into_iter().flatten().next() {
        return Some(path);
    }
    // Versions that publish no record name the session on their command line.
    if sid.is_empty() || !sid.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        return None;
    }
    let mut dirs = vec![PathBuf::from("/tmp/cc-socks")];
    if let Ok(meta) = fs::metadata(crate::util::home_dir()) {
        dirs.push(PathBuf::from(format!("/tmp/cc-socks-{}", meta.uid())));
    }
    for dir in dirs {
        let Ok(entries) = fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("sock") {
                continue;
            }
            let Some(pid) = path.file_stem().and_then(|s| s.to_str()).filter(|p| p.chars().all(|c| c.is_ascii_digit())) else {
                continue;
            };
            let Ok(out) = std::process::Command::new("/bin/ps").args(["-o", "command=", "-p", pid]).output() else {
                continue;
            };
            if command_runs_session(&String::from_utf8_lossy(&out.stdout), sid) {
                return Some(path);
            }
        }
    }
    None
}

/// Why the Claude app would refuse to open session `sid` right now: it takes in a session from
/// outside only once nothing else is running it. `None` when it can be opened.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ClaudeHeld {
    /// A run started by a program; it ends by itself.
    Background,
    /// Open in a terminal until the user closes it.
    Terminal,
}

fn claude_held_in(sessions_dir: &Path, sid: &str, runs_claude: &dyn Fn(i64) -> bool) -> Option<ClaudeHeld> {
    let mut held = None;
    for entry in fs::read_dir(sessions_dir).ok()?.flatten() {
        let Some(v) = fs::read_to_string(entry.path()).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) else { continue };
        if v.s("sessionId") != sid || !pid_alive(v.at("pid")) || !v.at("pid").as_i64().is_some_and(runs_claude) {
            continue;
        }
        if v.t("hostSessionId") {
            return None;
        }
        held = Some(if is_background_record(&v) { ClaudeHeld::Background } else { ClaudeHeld::Terminal });
    }
    held
}

pub fn claude_held(sid: &str) -> Option<ClaudeHeld> {
    if sid.is_empty() || sid.starts_with("codex-") || sid.starts_with("agy-") || claude_in_desktop(sid) {
        return None;
    }
    claude_held_in(&crate::util::home_dir().join(".claude/sessions"), sid, &pid_runs_claude)
}

/// Whether the Claude desktop app has session `sid` in its own list.
pub fn claude_in_desktop(sid: &str) -> bool {
    native_open_url(sid).is_some_and(|url| url.starts_with("claude://code/continue"))
}

/// The permission mode the Claude desktop app runs session `sid` in, if it is one of its sessions.
pub fn claude_desktop_permission_mode(sid: &str) -> Option<String> {
    let root = crate::util::home_dir().join("Library/Application Support/Claude/claude-code-sessions");
    for account in fs::read_dir(root).ok()?.flatten() {
        for space in fs::read_dir(account.path()).into_iter().flatten().flatten() {
            for file in fs::read_dir(space.path()).into_iter().flatten().flatten() {
                let name = file.file_name().to_string_lossy().to_string();
                if !name.starts_with("local_") || !name.ends_with(".json") {
                    continue;
                }
                let Some(v) = fs::read_to_string(file.path()).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) else {
                    continue;
                };
                if v.s("cliSessionId") == sid {
                    return v.opt_s("permissionMode").map(str::to_string);
                }
            }
        }
    }
    None
}

/// Whether Claude session `sid` has started working (or written anything) since `since_ms`:
/// busy in its registry, a registry update after that moment, or a newer transcript.
pub fn claude_picked_up_since(sid: &str, since_ms: f64) -> bool {
    let home = crate::util::home_dir();
    if let Ok(entries) = fs::read_dir(home.join(".claude/sessions")) {
        for e in entries.flatten() {
            let Some(v) = fs::read_to_string(e.path()).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) else {
                continue;
            };
            if v.s("sessionId") != sid {
                continue;
            }
            if v.s("status") == "busy" || v.at("statusUpdatedAt").as_f64().is_some_and(|t| t > since_ms) {
                return true;
            }
        }
    }
    if let Ok(projects) = fs::read_dir(home.join(".claude/projects")) {
        for p in projects.flatten() {
            if let Ok(meta) = fs::metadata(p.path().join(format!("{sid}.jsonl"))) {
                if mtime_ms_of(&meta) > since_ms {
                    return true;
                }
            }
        }
    }
    false
}

/// Writes one user message into a session's inbox. The session starts a turn on it when idle,
/// or reads it between tool calls when busy.
fn deliver_to_claude_inbox(sock: &Path, message: &str) -> bool {
    use std::io::Write;
    let Ok(mut stream) = std::os::unix::net::UnixStream::connect(sock) else { return false };
    let _ = stream.set_write_timeout(Some(Duration::from_secs(3)));
    let mut line = json!({ "type": "user", "message": { "role": "user", "content": message } }).to_string();
    line.push('\n');
    if let Ok(token) = std::env::var("CLAUDE_CODE_MESSAGING_TOKEN") {
        if !token.is_empty() {
            let auth = json!({ "type": "auth", "token": token }).to_string() + "\n";
            if stream.write_all(auth.as_bytes()).is_err() {
                return false;
            }
        }
    }
    let sent = stream.write_all(line.as_bytes()).and_then(|_| stream.flush()).is_ok();
    // Give the receiver a moment to read the line before the connection closes.
    std::thread::sleep(Duration::from_millis(200));
    sent
}

/// Whether a message to this session has to run as a background turn: no process holds it, and it
/// takes messages from outside.
pub fn claude_runs_in_background(harness_session: &Value) -> bool {
    let sid = harness_session.s("sessionId");
    !sid.is_empty()
        && std::env::var("EDGEDOCK_DISABLE_WAKE").ok().as_deref() != Some("1")
        && claude_inbox_socket(sid).is_none()
        && open_claude_holders(sid).is_empty()
        && claude_desktop_permission_mode(sid).as_deref() != Some("bypassPermissions")
        && !list_claude(&json!({}), &Clock::real(), false).iter().any(|s| s.session_id == sid && s.status != "idle")
}

/// Blocking (`claude --resume ... -p`, up to 120s). Callers must not hold the store lock.
///
/// Returns `{mode:'unavailable'}`, `{mode:'refused_bypass'}`, `{mode:'delivered'}`,
/// `{mode:'window_open'}`, `{mode:'busy', reason}`, `{mode:'failed', error}` or
/// `{mode:'resumed', reply}`. Options: those of `list_active_claude_sessions`, plus the extras
/// `homeDir` and `timeoutMs`.
pub fn forward_chat_to_claude_session(harness_session: &Value, message: &str, options: &Value) -> Value {
    let sid_value = harness_session.at("sessionId");
    if !truthy(sid_value) || std::env::var("EDGEDOCK_DISABLE_WAKE").ok().as_deref() == Some("1") {
        return json!({ "mode": "unavailable" });
    }
    let sid = js_str(sid_value);

    // A running session (desktop app or terminal) has its own inbox: the message goes straight
    // into that window and is answered there; the sync brings the answer back to the board.
    // Claude ignores messages from other programs in a session that skips all permission
    // checks (a safety rule): say so rather than send into a box that will not open.
    let mode = claude_desktop_permission_mode(&sid);
    if mode.as_deref() == Some("bypassPermissions") {
        return json!({ "mode": "refused_bypass" });
    }
    if !options.t("noInbox") {
        if let Some(sock) = claude_inbox_socket(&sid) {
            if deliver_to_claude_inbox(&sock, message) {
                return json!({ "mode": "delivered" });
            }
        }
        // Open somewhere but not reachable. A second process answering the same conversation
        // would split it in two: its answer would never show in the window that has it open.
        if !open_claude_holders(&sid).is_empty() {
            return json!({ "mode": "window_open" });
        }
    }

    let clock = Clock::from_options(options);
    let live_sessions = list_claude(options, &clock, false);
    let live = live_sessions.iter().find(|s| sid_value.as_str() == Some(s.session_id.as_str()));
    if matches!(live, Some(s) if s.status != "idle") {
        return json!({
            "mode": "busy",
            "reason": crate::trf!("主控会话 {} 正在执行中，消息已转入通信总线防冲突", "Session {} is busy; the message went to the bus so they don't collide", u16_prefix(&sid, 8)),
        });
    }

    let Some(claude_bin) = find_claude_bin(&home_base(options)) else {
        return json!({ "mode": "unavailable" });
    };

    let mut args = vec!["--resume", sid.as_str()];
    // A team member keeps what its lead gave it; its window, once it has one, sets the permission.
    let member = harness_session.at("member").is_object();
    let member_args = if member {
        let mut m = harness_session.at("member").clone();
        if let Some(mode) = mode.as_deref() {
            m.set("permission", crate::team_rules::claude_level(mode).name());
        }
        crate::team_rules::cli_options("claude", &m, m.s("sharedDir"))
    } else {
        Vec::new()
    };
    args.extend(member_args.iter().map(String::as_str));
    // The same permissions the session has in its window, no more and no less.
    if let Some(mode) = mode.as_deref().filter(|_| !member).map(|m| if m == "default" { "manual" } else { m }) {
        if matches!(mode, "acceptEdits" | "auto" | "manual" | "dontAsk" | "plan") {
            args.extend(["--permission-mode", mode]);
        }
    }
    let scope_args = crate::agent_launch::claude_args(harness_session.s("cwd"), APPEND_SYSTEM_PROMPT);
    args.extend(scope_args.iter().map(String::as_str));
    args.extend(["-p", message]);
    let timeout_ms = options.opt_n("timeoutMs").filter(|t| *t > 0.0).map(|t| t as u64).unwrap_or(FORWARD_TIMEOUT_MS);
    run_forward_cli(&claude_bin, &args, harness_session.opt_s("cwd"), timeout_ms)
}

/// Runs one non-interactive turn of an agent CLI and returns `{mode:'resumed', reply}` or
/// `{mode:'failed', error}`. Blocking.
fn run_forward_cli(bin: &str, args: &[&str], cwd: Option<&str>, timeout_ms: u64) -> Value {
    let mut command = crate::agent_launch::command(bin);
    command
        .args(args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    if let Some(cwd) = cwd {
        if fs::metadata(cwd).map(|m| m.is_dir()).unwrap_or(false) {
            command.current_dir(cwd);
        }
    }

    let failed = |stderr: &str, message: String| -> Value {
        let text = if stderr.is_empty() { message.as_str() } else { stderr };
        json!({ "mode": "failed", "error": u16_prefix(js_trim(text), 300) })
    };

    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(err) => {
            let code = match err.kind() {
                std::io::ErrorKind::NotFound => "ENOENT".to_string(),
                std::io::ErrorKind::PermissionDenied => "EACCES".to_string(),
                _ => err.to_string(),
            };
            return failed("", format!("spawn {bin} {code}"));
        }
    };
    // Node leaves the child's stdin as an open pipe for the whole run; keep it until the end.
    // Codex is the exception: `exec` with a prompt appends piped stdin to it and waits for EOF,
    // so an open pipe hangs the turn until the timeout. Close it at once there.
    let mut stdin = child.stdin.take();
    if args.first() == Some(&"exec") {
        drop(stdin.take());
    }
    let (Some(out_pipe), Some(err_pipe)) = (child.stdout.take(), child.stderr.take()) else {
        terminate(&mut child);
        let _ = child.wait();
        return failed("", "spawn failed".to_string());
    };
    let stdout = drain_pipe(out_pipe);
    let stderr = drain_pipe(err_pipe);

    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    let mut overflow: Option<&'static str> = None;
    let mut killed = false;
    let exit_ok = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.success(),
            Ok(None) => {}
            Err(_) => break false,
        }
        if stdout.overflow.load(Ordering::SeqCst) {
            overflow = Some("stdout");
        } else if stderr.overflow.load(Ordering::SeqCst) {
            overflow = Some("stderr");
        }
        if overflow.is_some() || Instant::now() >= deadline {
            terminate(&mut child);
            let _ = child.wait();
            killed = true;
            break false;
        }
        std::thread::sleep(Duration::from_millis(25));
    };
    drop(stdin);

    // Give the readers a moment to reach EOF (a grandchild may still hold the pipes open).
    let grace = Instant::now() + Duration::from_secs(2);
    while !(stdout.done.load(Ordering::SeqCst) && stderr.done.load(Ordering::SeqCst)) && Instant::now() < grace {
        std::thread::sleep(Duration::from_millis(10));
    }
    let stdout_text = String::from_utf8_lossy(&lock(&stdout.data)).into_owned();
    let stderr_text = String::from_utf8_lossy(&lock(&stderr.data)).into_owned();

    if !killed && overflow.is_none() {
        if stdout.overflow.load(Ordering::SeqCst) {
            overflow = Some("stdout");
        } else if stderr.overflow.load(Ordering::SeqCst) {
            overflow = Some("stderr");
        }
    }
    if let Some(stream) = overflow {
        return failed(&stderr_text, format!("{stream} maxBuffer length exceeded"));
    }
    if !exit_ok {
        let command_line = std::iter::once(bin).chain(args.iter().copied()).collect::<Vec<_>>().join(" ");
        return failed(&stderr_text, format!("Command failed: {command_line}\n{stderr_text}"));
    }
    json!({ "mode": "resumed", "reply": u16_prefix(js_trim(&stdout_text), 2000) })
}

/// A long turn (a review, a build) must not be cut off half way.
const FORWARD_CLI_TIMEOUT_MS: u64 = 30 * 60_000;

pub(crate) fn find_agent_cli(names: &[&str], extra: &[String]) -> Option<String> {
    let path_var = std::env::var("PATH").unwrap_or_default();
    for name in names {
        for dir in path_var.split(':').filter(|d| !d.is_empty()) {
            let full = node_join(dir, name);
            if is_executable_file(&full) {
                return Some(full);
            }
        }
    }
    extra.iter().find(|p| is_executable_file(p)).cloned()
}

/// Whether a board chat message can be handed to this session's own CLI: `Some(Err(reason))`
/// when the session is in the middle of a turn, `Some(Ok(bin))` when it can be resumed, `None`
/// when the provider has no CLI here. Options: `codexBin` / `agyBin` override the lookup.
pub fn cli_session_forward_target(harness_session: &Value, options: &Value) -> Option<Result<String, String>> {
    let provider = harness_session.s("provider");
    let sid = harness_session.opt_s("sessionId")?;
    if std::env::var("EDGEDOCK_DISABLE_WAKE").ok().as_deref() == Some("1") && !options.t("forceWake") {
        return None;
    }
    let clock = Clock::from_options(options);
    let home = home_base(options);
    let (live, bin, label) = match provider {
        "codex" => (
            list_codex(
                dir_option(options, "codexSessionsDir", &[".codex", "sessions"]),
                45.0 * 60_000.0,
                50.0,
                false,
                &clock,
            ),
            options.opt_s("codexBin").map(str::to_string).or_else(|| {
                find_agent_cli(
                    &["codex"],
                    &[
                        "/Applications/ChatGPT.app/Contents/Resources/codex-cli/CodexCLI.app/Contents/MacOS/codex".to_string(),
                        "/Applications/Codex.app/Contents/Resources/codex".to_string(),
                    ],
                )
            }),
            "Codex",
        ),
        "antigravity" => (
            list_agy(dir_option(options, "brainDir", &[".gemini", "antigravity", "brain"]), 45.0 * 60_000.0, 50.0, &clock),
            options.opt_s("agyBin").map(str::to_string).or_else(|| {
                find_agent_cli(&["agy"], &[node_join(&node_join(&node_join(&home, ".local"), "bin"), "agy")])
                    // The app alone is enough for its own conversations.
                    .or_else(|| Some("agy".to_string()))
            }),
            "Antigravity",
        ),
        _ => return None,
    };
    if live.iter().any(|s| s.session_id == sid && s.status != "idle") {
        return Some(Err(crate::trf!("{label} 会话正在执行中，没有打断它；等它停下来后再发一次", "The {label} session is busy; didn't interrupt it. Send again once it stops.")));
    }
    bin.map(Ok)
}

/// `codex -c` override that lets a run EdgeDock starts call EdgeDock's MCP tools without an
/// approval prompt (a background run has nobody to answer one, and Codex cancels the call).
pub(crate) const CODEX_EDGEDOCK_TOOLS_OK: &str = "mcp_servers.edgedock.default_tools_approval_mode=\"approve\"";

/// Blocking: sends one message into a Codex / Antigravity conversation through its CLI
/// (`codex exec resume <id> <msg>` / `agy --conversation <id> -p <msg>`).
pub fn forward_chat_to_cli_session(harness_session: &Value, bin: &str, message: &str, options: &Value) -> Value {
    let sid = harness_session.s("sessionId");
    let raw_id = sid.strip_prefix("codex-").or_else(|| sid.strip_prefix("agy-")).unwrap_or(sid);
    let timeout_ms =
        options.opt_n("timeoutMs").filter(|t| *t > 0.0).map(|t| t as u64).unwrap_or(FORWARD_CLI_TIMEOUT_MS);
    // Antigravity's command line keeps its own conversations and cannot open the app's: those are
    // reached through the app, so the message also shows up in its window.
    let home = home_base(options);
    if harness_session.s("provider") == "antigravity"
        && Path::new(&home).join(".gemini/antigravity/brain").join(raw_id).is_dir()
        && options.opt_s("agyBin").is_none()
    {
        antigravity_hub_or_open(&home);
        return match send_to_antigravity(&home, raw_id, message) {
            Ok(()) => json!({ "mode": "delivered" }),
            Err(e) => json!({ "mode": "failed", "error": e }),
        };
    }
    let member_args = match harness_session.at("member") {
        m if m.is_object() => crate::team_rules::cli_options("codex", m, m.s("sharedDir")),
        _ => Vec::new(),
    };
    let scope_args = crate::agent_launch::codex_args();
    let args: Vec<&str> = if harness_session.s("provider") == "codex" {
        // Nobody can answer an approval prompt in this run, so let it use EdgeDock's own tools
        // (they only talk to this board); everything else keeps the user's settings.
        let mut args = vec!["exec", "resume", "--skip-git-repo-check", "-c", CODEX_EDGEDOCK_TOOLS_OK];
        args.extend(scope_args.iter().chain(&member_args).map(String::as_str));
        args.extend(["--", raw_id, message]);
        args
    } else {
        vec!["--conversation", raw_id, "-p", message]
    };
    let res = run_forward_cli(bin, &args, harness_session.opt_s("cwd"), timeout_ms);
    // The Codex desktop app keeps the conversations it has open to itself; a second writer is
    // refused. Leave the message in that conversation's queue for the app to pick up instead.
    let held = res.s("error").contains("active writer") || res.s("error").contains("thread-store conflict");
    if harness_session.s("provider") == "codex" && res.s("mode") == "failed" && held {
        let queued = run_forward_cli(bin, &["queue", "--thread", raw_id, "--message", message], None, 60_000);
        if queued.s("mode") == "resumed" {
            return json!({ "mode": "queued" });
        }
        return queued;
    }
    res
}

/// Codex desktop's "Follow-up behavior" while a task runs: queue, steer or interrupt
/// (`[desktop] followUpQueueMode` in ~/.codex/config.toml; steer when not set).
fn codex_follow_up_mode(home: &str) -> String {
    let text = fs::read_to_string(node_join(&node_join(home, ".codex"), "config.toml")).unwrap_or_default();
    let mut in_desktop = false;
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            in_desktop = line == "[desktop]";
        } else if in_desktop {
            if let Some(v) = line.strip_prefix("followUpQueueMode") {
                return v.trim_start_matches([' ', '=']).trim().trim_matches('"').to_string();
            }
        }
    }
    "steer".to_string()
}

/// The running Antigravity app's local service, from the hub file it leaves for its own
/// `agy` command line: (port, csrf token), newest first.
fn antigravity_hubs(home: &str) -> Vec<(u64, String)> {
    let dir = node_join(&node_join(&node_join(home, ".gemini"), "antigravity"), "daemon");
    let mut files: Vec<(SystemTime, PathBuf)> = fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            n.starts_with("hub_") && n.ends_with(".json")
        })
        .map(|e| (e.metadata().and_then(|m| m.modified()).unwrap_or(UNIX_EPOCH), e.path()))
        .collect();
    files.sort_by(|a, b| b.0.cmp(&a.0));
    files
        .into_iter()
        .filter_map(|(_, p)| {
            let v: Value = serde_json::from_str(&fs::read_to_string(p).ok()?).ok()?;
            // The app leaves this file behind when it is killed.
            if v.get("pid").is_some_and(|pid| !pid_alive(pid)) {
                return None;
            }
            let port = v.get("httpPort")?.as_u64()?;
            let token = v.get("csrfToken")?.as_str()?.to_string();
            Some((port, token))
        })
        .collect()
}

/// Whether this Mac has the Antigravity app (not just its command line).
pub fn antigravity_app_installed() -> bool {
    Path::new("/Applications/Antigravity.app").is_dir() || Path::new(&home_base(&Value::Null)).join("Applications/Antigravity.app").is_dir()
}

/// The running Antigravity app's service, starting the app if need be.
fn antigravity_hub_or_open(home: &str) -> Option<(u64, String)> {
    if let Some(hub) = antigravity_hubs(home).into_iter().next() {
        return Some(hub);
    }
    // Opened behind whatever you are doing (-g): the screen stays as it is.
    let opened = std::process::Command::new("/usr/bin/open").args(["-g", "-b", "com.google.antigravity"]).status();
    if !opened.is_ok_and(|s| s.success()) {
        return None;
    }
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(500));
        if let Some(hub) = antigravity_hubs(home).into_iter().next() {
            return Some(hub);
        }
    }
    None
}

/// The settings the newest message of an Antigravity conversation was sent with.
fn agy_message_config(port: u64, token: &str, cid: &str, summary: &Value) -> Option<Value> {
    let offset = summary.at("lastUserInputStepIndex").as_u64().unwrap_or(0);
    let res = agy_call(port, token, "GetCascadeTrajectorySteps", &json!({ "cascadeId": cid, "stepOffset": offset }), 5)?;
    let input = res.arr("steps").iter().find(|s| s.at("userInput").is_object())?.at("userInput").clone();
    ["userConfig", "lastUserConfig"].iter().map(|k| input.at(k)).find(|c| !c.at("plannerConfig").s("planModel").is_empty()).cloned()
}

/// Starts a team member's conversation inside the Antigravity app and returns its board id.
/// Err when the app can't do it (the caller may fall back to the command line).
pub fn start_antigravity_conversation(member: &Value, folders: &[&str], prompt: &str) -> Result<String, String> {
    let home = home_base(&Value::Null);
    let gone = || crate::util::tr("Antigravity 没在运行", "Antigravity isn't running").to_string();
    let (port, token) = antigravity_hub_or_open(&home).ok_or_else(gone)?;
    // A new conversation has no settings of its own yet: start from the ones you last used.
    let all = agy_call(port, &token, "GetAllCascadeTrajectories", &json!({}), 10).ok_or_else(gone)?;
    let mut recent: Vec<(&String, &Value)> = all.at("trajectorySummaries").as_object().map(|m| m.iter().collect()).unwrap_or_default();
    recent.sort_by(|a, b| b.1.s("lastUserInputTime").cmp(a.1.s("lastUserInputTime")));
    let mut config = recent.iter().take(8).find_map(|(cid, s)| agy_message_config(port, &token, cid, s)).ok_or_else(|| {
        crate::util::tr("请先在 Antigravity 里开过一次会话", "Start one conversation in Antigravity first").to_string()
    })?;
    let mut models: Vec<(String, String)> = Vec::new();
    if let Some(list) = agy_call(port, &token, "GetCascadeModelConfigData", &json!({}), 10) {
        for m in list.arr("clientModelConfigs") {
            models.push((m.s("label").to_string(), m.at("modelOrAlias").s("model").to_string()));
        }
    }
    crate::team_rules::apply_to_agy_config(&mut config, member, &models);
    let uris: Vec<String> = folders.iter().map(|f| format!("file://{}", f.replace('%', "%25").replace(' ', "%20").replace('#', "%23"))).collect();
    let started = agy_call(
        port,
        &token,
        "StartCascade",
        &json!({ "workspaceUris": uris, "source": "CORTEX_TRAJECTORY_SOURCE_CASCADE_CLIENT", "trajectoryType": "CORTEX_TRAJECTORY_TYPE_CASCADE" }),
        20,
    )
    .ok_or_else(|| crate::util::tr("Antigravity 没能新建会话", "Antigravity couldn't start a conversation").to_string())?;
    let cid = started.s("cascadeId").to_string();
    if cid.is_empty() {
        return Err(crate::util::tr("Antigravity 没能新建会话", "Antigravity couldn't start a conversation").to_string());
    }
    // The app's overall setting may be "never ask", which would let a member push or touch other
    // files unasked. This is the conversation's own setting: free inside its folders (sandboxed),
    // asks for anything beyond. Without it the member does not start.
    agy_call(
        port,
        &token,
        "UpdateConversationAnnotations",
        &json!({ "cascadeId": cid, "annotations": { "permissionPreset": "AGENT_PERMISSION_PRESET_DEFAULT" }, "mergeAnnotations": true }),
        10,
    )
    .ok_or_else(|| crate::util::tr("没能给 Antigravity 组员设好权限，没有开始", "Couldn't set the Antigravity member's permissions, so it didn't start").to_string())?;
    agy_call(
        port,
        &token,
        "SendUserCascadeMessage",
        &json!({ "cascadeId": cid, "items": [{ "text": prompt }], "cascadeConfig": config }),
        20,
    )
    .ok_or_else(|| crate::util::tr("Antigravity 没收下任务", "Antigravity didn't take the task").to_string())?;
    Ok(format!("agy-{cid}"))
}

/// Marks the sessions that were archived or deleted in their own app (`putAway`), so the rail
/// drops them too; one taken out of the archive comes back. Returns whether anything changed.
pub fn mark_put_away(state: &mut Value) -> bool {
    mark_put_away_in(state, &home_base(&Value::Null))
}

fn mark_put_away_in(state: &mut Value, home: &str) -> bool {
    let home = Path::new(home);
    let names = |dir: PathBuf| -> Vec<String> {
        fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect()
    };
    // Codex moves the log of an archived conversation here.
    let codex: HashSet<String> = names(home.join(".codex/archived_sessions"))
        .iter()
        .filter_map(|n| n.strip_suffix(".jsonl"))
        .filter_map(|n| n.get(n.len().checked_sub(36)?..).map(str::to_string))
        .collect();
    // Antigravity removes the folder of a deleted one. No folders at all: not installed, unknown.
    let agy: HashSet<String> = ["antigravity", "antigravity-cli"].iter().flat_map(|d| names(home.join(".gemini").join(d).join("brain"))).collect();
    let mut claude: HashSet<String> = HashSet::new();
    let root = home.join("Library/Application Support/Claude/claude-code-sessions");
    for space in names(root.clone()).iter().flat_map(|a| names(root.join(a)).into_iter().map(|s| root.join(a).join(s)).collect::<Vec<_>>()) {
        for file in names(space.clone()).iter().filter(|n| n.starts_with("local_") && n.ends_with(".json")) {
            if let Some(v) = fs::read_to_string(space.join(file)).ok().and_then(|t| parse_json(&t)).filter(|v| v.t("isArchived")) {
                claude.insert(v.s("cliSessionId").to_string());
            }
        }
    }
    let mut changed = false;
    for a in state.arr_mut("agents").iter_mut().filter(|a| a.s("role") == "master" && a.t("sessionId")) {
        let sid = a.s("sessionId");
        let gone = if let Some(id) = sid.strip_prefix("codex-") {
            codex.contains(id)
        } else if let Some(id) = sid.strip_prefix("agy-") {
            !agy.is_empty() && !agy.contains(id)
        } else {
            claude.contains(sid)
        };
        if gone != a.t("putAway") {
            if gone {
                a.set("putAway", true);
            } else if let Some(o) = a.as_object_mut() {
                o.remove("putAway");
            }
            changed = true;
        }
    }
    changed
}

/// The log of a Claude or Codex session, listed on the board or not.
fn session_log(home: &str, sid: &str) -> Option<PathBuf> {
    let id = sid.strip_prefix("codex-").unwrap_or(sid);
    if let Some(p) = lock(watched_logs()).iter().find(|p| p.to_string_lossy().contains(id)) {
        return Some(p.clone());
    }
    fn find(dir: &Path, id: &str, depth: u8) -> Option<PathBuf> {
        let mut entries: Vec<PathBuf> = fs::read_dir(dir).ok()?.flatten().map(|e| e.path()).collect();
        entries.sort_by(|a, b| b.cmp(a));
        let ends = format!("{id}.jsonl");
        if let Some(p) = entries.iter().find(|p| p.to_string_lossy().ends_with(&ends)) {
            return Some(p.clone());
        }
        if depth == 0 { None } else { entries.iter().filter(|p| p.is_dir()).find_map(|p| find(p, id, depth - 1)) }
    }
    if sid.starts_with("codex-") {
        find(&Path::new(home).join(".codex/sessions"), id, 3)
    } else {
        find(&Path::new(home).join(".claude/projects"), id, 1)
    }
}

/// How far session `sid` may go on its own right now, from its app's own record.
pub fn session_level(sid: &str) -> crate::team_rules::Level {
    use crate::team_rules::{claude_level, codex_level, Level};
    let home = home_base(&Value::Null);
    let newest_line = |path: &Path, needle: &str| -> Option<Value> {
        let text = read_tail_text(path, 16 << 20);
        text.lines().rev().filter(|l| l.contains(needle)).find_map(parse_json)
    };
    // Whatever its setting, Antigravity works inside the project without asking.
    if sid.starts_with("agy-") {
        return Level::Auto;
    }
    if sid.starts_with("codex-") {
        let watched = session_log(&home, sid);
        return watched
            .and_then(|p| newest_line(&p, "\"turn_context\""))
            .map(|v| codex_level(v.at("payload")))
            .unwrap_or(Level::Ask);
    }
    if let Some(mode) = claude_desktop_permission_mode(sid) {
        return claude_level(&mode);
    }
    let watched = session_log(&home, sid);
    watched
        .and_then(|p| newest_line(&p, "\"permissionMode\""))
        .map(|v| claude_level(v.s("permissionMode")))
        .unwrap_or(Level::Ask)
}

fn agy_call(port: u64, token: &str, method: &str, body: &Value, secs: u64) -> Option<Value> {
    let url = format!("http://127.0.0.1:{port}/exa.language_server_pb.LanguageServerService/{method}");
    ureq::post(&url)
        .set("x-codeium-csrf-token", token)
        .timeout(Duration::from_secs(secs))
        .send_json(body.clone())
        .ok()?
        .into_json::<Value>()
        .ok()
}

/// A short line saying what a tool call is about to do (the command, the file, the address).
fn agy_tool_detail(call: &Value) -> String {
    let args = call.opt_s("argumentsJson").and_then(parse_json).unwrap_or(Value::Null);
    for key in ["CommandLine", "command", "commandLine", "TargetFile", "AbsolutePath", "path", "Url", "url"] {
        if let Some(v) = args.opt_s(key).filter(|v| !v.is_empty()) {
            return u16_prefix(js_trim(v), 300).to_string();
        }
    }
    u16_prefix(&args.to_string(), 200).to_string()
}

/// Project folders the running app named, by conversation. `conversation_summaries.db` gets a new
/// conversation only some time later, and until then it could not join its project's crew.
fn agy_folders() -> &'static Mutex<HashMap<String, String>> {
    static F: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
    F.get_or_init(Default::default)
}

fn agy_summary_folder(summary: &Value) -> Option<String> {
    let uri = summary.arr("workspaces").first()?.opt_s("workspaceFolderAbsoluteUri")?.strip_prefix("file://")?.to_string();
    let path = crate::http::percent_decode(&uri, false).trim_end_matches('/').to_string();
    (!path.is_empty()).then_some(path)
}

/// For each running Antigravity conversation: (question it asks you, thing it waits for you to
/// approve, tool it is running), read from the running app's local service. Empty when the app is
/// not running. Its log only gets a step once the step is over; this has it from the start.
fn antigravity_live(home: &str) -> HashMap<String, (Value, Value, Value)> {
    let mut out = HashMap::new();
    let Some((port, token)) = antigravity_hubs(home).into_iter().next() else { return out };
    let Some(all) = agy_call(port, &token, "GetAllCascadeTrajectories", &json!({}), 2) else { return out };
    let Some(map) = all.at("trajectorySummaries").as_object() else { return out };
    let folders = map.iter().filter_map(|(cid, s)| Some((cid.clone(), agy_summary_folder(s)?)));
    lock(agy_folders()).extend(folders);
    for (cid, summary) in map {
        if summary.s("status") == "CASCADE_RUN_STATUS_IDLE" || summary.s("status").is_empty() {
            continue;
        }
        let count = summary.at("stepCount").as_u64().unwrap_or(0);
        let offset = count.saturating_sub(8);
        let Some(res) = agy_call(port, &token, "GetCascadeTrajectorySteps", &json!({ "cascadeId": cid, "stepOffset": offset }), 2)
        else {
            continue;
        };
        let steps = res.arr("steps");
        let mut question = Value::Null;
        let mut approval = Value::Null;
        let mut activity = Value::Null;
        for (i, step) in steps.iter().enumerate() {
            let status = step.s("status");
            if !matches!(status, "CORTEX_STEP_STATUS_WAITING" | "CORTEX_STEP_STATUS_PENDING" | "CORTEX_STEP_STATUS_RUNNING") {
                continue;
            }
            let call = step.at("metadata").at("toolCall");
            let args = call.opt_s("argumentsJson").and_then(parse_json).unwrap_or(Value::Null);
            if let Some(text) = describe_agy_call(call.s("name"), &args) {
                activity = json!({ "text": text, "at": step.at("metadata").at("createdAt").clone() });
            }
            if step.s("type") == "CORTEX_STEP_TYPE_ASK_QUESTION" {
                let mut entries = step.at("askQuestion").arr("questions").to_vec();
                if entries.is_empty() {
                    entries = args.arr("questions").to_vec();
                }
                let questions: Vec<Value> = entries
                    .iter()
                    .filter(|q| q.t("question"))
                    .map(|q| {
                        let options: Vec<Value> = q
                            .arr("options")
                            .iter()
                            .enumerate()
                            .map(|(n, o)| match o.as_str() {
                                Some(t) => json!({ "label": t, "id": (n + 1).to_string() }),
                                None => json!({ "label": o.s("text"), "id": o.s("id") }),
                            })
                            .collect();
                        let multi = q.t("isMultiSelect") || q.t("is_multi_select");
                        json!({ "question": q.s("question"), "multiSelect": multi, "options": options })
                    })
                    .collect();
                if !questions.is_empty() {
                    question = json!({
                        "toolUseId": call.at("id").clone(),
                        "askedAt": step.at("metadata").at("createdAt").clone(),
                        "provider": "antigravity",
                        "conversationId": cid,
                        "trajectoryId": summary.at("trajectoryId").clone(),
                        "stepIndex": offset + i as u64,
                        "questions": questions,
                    });
                }
            } else if status == "CORTEX_STEP_STATUS_WAITING" && call.is_object() {
                approval = json!({
                    "provider": "antigravity",
                    "tool": call.s("name"),
                    "detail": agy_tool_detail(call),
                    "since": step.at("metadata").at("createdAt").clone(),
                });
                // The app's own permission card, which can be answered from here as well.
                if step.at("requestedInteraction").at("permission").is_object() {
                    approval.set("id", format!("agy:{cid}:{}:{}", summary.s("trajectoryId"), offset + i as u64));
                    // Uncut, to judge who may answer it.
                    let full = ["CommandLine", "TargetFile", "AbsolutePath"].iter().find_map(|k| args.opt_s(k)).unwrap_or("");
                    approval.set("fullDetail", full);
                    let resource = step.at("requestedInteraction").at("permission").at("resource");
                    if resource.s("action") == "mcp" {
                        approval.set("mcp", format!("{}#{}", resource.s("target"), args.at("Arguments").s("action")));
                    }
                }
            }
        }
        if question.is_object() || approval.is_object() || activity.is_object() {
            out.insert(cid.clone(), (question, approval, activity));
        }
    }
    out
}

/// Answers a question an Antigravity conversation asked, the way its own question card does.
/// `answers[i]` = `{ selected: [option labels], other: text }` for question i.
pub fn answer_antigravity_question(pending: &Value, answers: &Value, options: &Value) -> Result<(), String> {
    let Some((port, token)) = antigravity_hubs(&home_base(options)).into_iter().next() else {
        return Err(crate::util::tr("Antigravity 没在运行", "Antigravity isn't running").to_string());
    };
    let responses: Vec<Value> = pending
        .arr("questions")
        .iter()
        .enumerate()
        .map(|(i, q)| {
            let a = answers.get(i).cloned().unwrap_or(Value::Null);
            let picked: Vec<&str> = a.arr("selected").iter().filter_map(|v| v.as_str()).collect();
            let opts: Vec<Value> = q.arr("options").iter().map(|o| json!({ "id": o.s("id"), "text": o.s("label") })).collect();
            let ids: Vec<Value> = q
                .arr("options")
                .iter()
                .filter(|o| picked.contains(&o.s("label")))
                .map(|o| Value::from(o.s("id")))
                .collect();
            let mut r = json!({ "question": q.s("question"), "options": opts, "isMultiSelect": q.t("multiSelect"), "selectedOptionIds": ids });
            if let Some(other) = a.opt_s("other").map(js_trim).filter(|t| !t.is_empty()) {
                r.set("writeInResponse", other);
            }
            r
        })
        .collect();
    let body = json!({
        "conversationId": pending.s("conversationId"),
        "interaction": {
            "trajectoryId": pending.at("trajectoryId").clone(),
            "stepIndex": pending.at("stepIndex").clone(),
            "askQuestion": { "responses": responses },
        },
    });
    let url = format!("http://127.0.0.1:{port}/exa.language_server_pb.LanguageServerService/HandleCascadeUserInteraction");
    match ureq::post(&url).set("x-codeium-csrf-token", &token).timeout(Duration::from_secs(15)).send_json(body) {
        Ok(_) => Ok(()),
        Err(ureq::Error::Status(code, resp)) => Err(format!("{code} {}", u16_prefix(&resp.into_string().unwrap_or_default(), 200))),
        Err(e) => Err(e.to_string()),
    }
}

/// Answers an Antigravity permission card. `id` is the one `antigravity_live` gave it. "Allow"
/// covers this one request, nothing after it.
pub fn answer_antigravity_permission(id: &str, allow: bool) -> Result<(), String> {
    let parts: Vec<&str> = id.split(':').collect();
    let (["agy", conversation, trajectory, step], Some((port, token))) =
        (parts.as_slice(), antigravity_hubs(&home_base(&Value::Null)).into_iter().next())
    else {
        return Err(crate::util::tr("Antigravity 没在运行", "Antigravity isn't running").to_string());
    };
    let step: u64 = step.parse().map_err(|_| "bad id".to_string())?;
    let mut permission = json!({ "allow": allow });
    if allow {
        permission.set("scope", "PERMISSION_SCOPE_ONCE");
    }
    let body = json!({
        "cascadeId": conversation,
        "interaction": { "trajectoryId": trajectory, "stepIndex": step, "permission": permission },
    });
    agy_call(port, &token, "HandleCascadeUserInteraction", &body, 10)
        .map(|_| ())
        .ok_or_else(|| crate::util::tr("这个请求已经在 Antigravity 里处理过了", "This request was already answered in Antigravity").to_string())
}

/// Whether an Antigravity conversation on the board is working (its log lags behind it).
pub fn antigravity_busy(state: &Value) -> bool {
    state.arr("harnessSessions").iter().any(|s| s.s("provider") == "antigravity" && s.s("status") != "idle")
}

/// Whether `path` is one of the files a session on the board is showing (the only files the
/// board may open or serve).
pub fn is_shown_file(state: &Value, path: &str) -> bool {
    !path.is_empty()
        && state.arr("agents").iter().any(|a| a.arr("sessionFiles").iter().any(|f| f.s("path") == path))
}

/// A board message for a Codex / Antigravity conversation that is in the middle of a task,
/// handed over the way that app's own box would. Ok(note for the chat) or Err(reason).
///   Codex: its queue (the only way in from outside); the note says so when its setting is steer.
///   Antigravity: straight into the conversation; the app applies its own default.
pub fn deliver_mid_task(harness_session: &Value, message: &str, options: &Value) -> Result<String, String> {
    let sid = harness_session.s("sessionId");
    let raw_id = sid.strip_prefix("codex-").or_else(|| sid.strip_prefix("agy-")).unwrap_or(sid);
    let home = home_base(options);
    if harness_session.s("provider") == "codex" {
        let bin = options.opt_s("codexBin").map(str::to_string).or_else(|| {
            find_agent_cli(
                &["codex"],
                &[
                    "/Applications/ChatGPT.app/Contents/Resources/codex-cli/CodexCLI.app/Contents/MacOS/codex".to_string(),
                    "/Applications/Codex.app/Contents/Resources/codex".to_string(),
                ],
            )
        });
        let Some(bin) = bin else { return Err(crate::util::tr("这台电脑上没找到 Codex 的命令行", "No Codex command line on this Mac").to_string()) };
        let res = run_forward_cli(&bin, &["queue", "--thread", raw_id, "--message", message], None, 60_000);
        if res.s("mode") != "resumed" {
            return Err(res.s("error").to_string());
        }
        return Ok(match codex_follow_up_mode(&home).as_str() {
            "queue" => crate::util::tr("Codex 正在执行任务，已按它的设置排上队，这一步做完会接着处理。", "Codex is busy; queued per its settings and it'll pick this up after the current step.").to_string(),
            _ => crate::util::tr(
                "Codex 的设置是在任务中补发，但它的会话只能在 Codex 自己的窗口里补发；从看板只能排队：已排上队，这一步做完会接着处理。",
                "Codex is set to steer mid-task, but that only works from its own window; from the board it can only queue. Queued; it'll pick this up after the current step.",
            )
            .to_string(),
        });
    }
    send_to_antigravity(&home, raw_id, message).map(|_| {
        crate::util::tr("已交给 Antigravity，按它自己的设置处理（排队或在当前任务里补发）。", "Handed to Antigravity; it'll queue it or steer the current task per its own settings.").to_string()
    })
}

/// Puts a message into a conversation of the running Antigravity app, the way its own box does.
fn send_to_antigravity(home: &str, raw_id: &str, message: &str) -> Result<(), String> {
    let hubs = antigravity_hubs(home);
    if hubs.is_empty() {
        return Err(crate::util::tr("Antigravity 没在运行", "Antigravity isn't running").to_string());
    }
    let body = json!({ "cascadeId": raw_id, "items": [{ "text": message }] });
    let mut last = String::new();
    for (port, token) in hubs {
        let url = format!("http://127.0.0.1:{port}/exa.language_server_pb.LanguageServerService/SendUserCascadeMessage");
        match ureq::post(&url).set("x-codeium-csrf-token", &token).timeout(Duration::from_secs(20)).send_json(body.clone()) {
            Ok(_) => return Ok(()),
            Err(ureq::Error::Status(code, resp)) => {
                last = format!("{code} {}", u16_prefix(&resp.into_string().unwrap_or_default(), 200));
            }
            Err(e) => last = e.to_string(),
        }
    }
    Err(last)
}

// ───────────────────────────────────── tests ─────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> TempDir {
            static N: AtomicU64 = AtomicU64::new(0);
            let dir = std::env::temp_dir().join(format!(
                "vp-sync-{tag}-{}-{}-{}",
                std::process::id(),
                now_ms(),
                N.fetch_add(1, Ordering::SeqCst)
            ));
            fs::create_dir_all(&dir).unwrap();
            // Resolve /var → /private/var style links so paths match what the code reports.
            TempDir(dir.canonicalize().unwrap())
        }
        fn path(&self, rel: &str) -> String {
            self.0.join(rel).to_string_lossy().into_owned()
        }
        fn mkdir(&self, rel: &str) -> String {
            let p = self.0.join(rel);
            fs::create_dir_all(&p).unwrap();
            p.to_string_lossy().into_owned()
        }
        /// Writes a file and back-dates it so it is outside the "racy" window.
        fn write(&self, rel: &str, body: impl AsRef<[u8]>) -> String {
            self.write_aged(rel, body, 10)
        }
        fn write_aged(&self, rel: &str, body: impl AsRef<[u8]>, age_secs: u64) -> String {
            let p = self.0.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, body).unwrap();
            set_age(&p, age_secs);
            p.to_string_lossy().into_owned()
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_busy_session_does_not_push_out_the_chat_of_a_quiet_one() {
        let msg = |sid: &str, n: usize| json!({"sessionId": sid, "content": n});
        let mut all: Vec<Value> = (0..6).map(|n| msg("quiet", n)).collect();
        all.extend((0..200).map(|n| msg("busy", n)));
        trim_messages(&mut all);
        assert_eq!(all.len(), 120);
        assert_eq!(all.iter().filter(|m| m.s("sessionId") == "quiet").count(), 6);
        assert_eq!(all.last().unwrap().at("content"), &json!(199));
        // Many sessions: each keeps its latest ones.
        let mut many: Vec<Value> = (0..20).flat_map(|n| (0..12).map(move |s| (s, n))).map(|(s, n)| msg(&format!("s{s}"), n)).collect();
        trim_messages(&mut many);
        assert_eq!(many.len(), 12 * 16);
        assert_eq!(many[0].at("content"), &json!(4));
    }

    #[test]
    fn antigravity_names_the_project_folder_of_a_conversation() {
        let s = json!({"workspaces": [{"workspaceFolderAbsoluteUri": "file:///Users/dev/%E5%87%80%E5%8C%96%20x/"}]});
        assert_eq!(agy_summary_folder(&s).as_deref(), Some("/Users/dev/净化 x"));
        assert_eq!(agy_summary_folder(&json!({"workspaces": []})), None);
        assert_eq!(agy_summary_folder(&json!({})), None);
    }

    #[test]
    fn a_claude_session_that_exits_is_read_once_more_and_shown_idle() {
        let home = TempDir::new("exit");
        let sid = "2783672c-6895-4541-80f8-27246efbaae3";
        let meta = format!(".claude/sessions/{}.json", std::process::id());
        let line = |role: &str, id: &str, text: &str| {
            json!({"type": role, "uuid": id, "timestamp": crate::util::now_iso(), "sessionId": sid,
                   "message": {"role": role, "content": [{"type": "text", "text": text}]}}).to_string()
        };
        let log = format!(".claude/projects/p/{sid}.jsonl");
        let asked = line("user", "u1", "please run the long job");
        home.write(&log, format!("{asked}\n"));
        home.write(&meta, json!({"pid": std::process::id(), "sessionId": sid, "cwd": "/Users/dev/p", "name": "job", "status": "busy", "updatedAt": now_ms()}).to_string());
        let opts = json!({ "sessionsDir": home.path(".claude/sessions"), "projectsDir": home.path(".claude/projects"), "autoCreateTracks": true });
        let mut store = Store::in_memory(json!({"agents": [], "tracks": [], "tasks": [], "epics": [], "masterMessages": []}));
        sync_harness_session_into_store(&mut store, &opts);
        assert_eq!(store.state.arr("tracks")[0].at("harnessSession").s("status"), "busy");
        // It answers and exits between two looks.
        home.write(&log, format!("{asked}\n{}\n", line("assistant", "a1", "All finished.")));
        fs::remove_file(home.path(&meta)).unwrap();
        // Another session is still there.
        home.write(".claude/sessions/9.json", json!({"pid": std::process::id(), "sessionId": "other", "cwd": "/Users/dev/q", "status": "idle", "updatedAt": now_ms()}).to_string());
        for _ in 0..2 {
            sync_harness_session_into_store(&mut store, &opts);
            let track = store.state.arr("tracks").iter().find(|t| t.s("sessionId") == sid).unwrap();
            assert_eq!(track.at("harnessSession").s("status"), "idle");
            assert!(!track.at("harnessSession").t("alive"));
            assert!(store.state.arr("masterMessages").iter().any(|m| m.s("content") == "All finished."));
            let agent = store.state.arr("agents").iter().find(|a| a.s("sessionId") == sid).unwrap();
            assert_eq!(agent.s("status"), "idle");
        }
        assert!(just_closed_claude(&store.state, &[], &opts, &Clock::real()).iter().all(|s| s.session_id != sid), "only once");
    }

    #[test]
    fn sessions_archived_or_deleted_in_their_app_leave_the_rail_and_can_come_back() {
        let home = TempDir::new("away");
        let gone = "01a29d8a-6561-7ce2-8907-cf0d5193ef26";
        home.write(&format!(".codex/archived_sessions/rollout-2026-12-22T22-37-02-{gone}.jsonl"), "{}");
        home.mkdir(".gemini/antigravity/brain/kept");
        let entry = "Library/Application Support/Claude/claude-code-sessions/a/b/local_1.json";
        home.write(entry, r#"{"cliSessionId":"c1","isArchived":true}"#);
        let sids = [format!("codex-{gone}"), "codex-other".into(), "agy-kept".into(), "agy-deleted".into(), "c1".into(), "c2".into()];
        let agents: Vec<Value> = sids.iter().map(|s| json!({"role": "master", "sessionId": s})).collect();
        let mut state = json!({ "agents": agents });
        let away = |s: &Value| -> Vec<bool> { s.arr("agents").iter().map(|a| a.t("putAway")).collect() };
        let root = home.path("");
        assert!(mark_put_away_in(&mut state, &root));
        assert_eq!(away(&state), [true, false, false, true, true, false]);
        assert!(!mark_put_away_in(&mut state, &root), "nothing new");
        home.write(entry, r#"{"cliSessionId":"c1","isArchived":false}"#);
        assert!(mark_put_away_in(&mut state, &root));
        assert!(!away(&state)[4]);
        // Without Antigravity's folder nothing is known about its conversations.
        fs::remove_dir_all(home.path(".gemini")).unwrap();
        mark_put_away_in(&mut state, &root);
        assert!(!away(&state)[3]);
    }

    fn set_mtime(path: &Path, t: SystemTime) {
        // The owner may set times through a read-only handle, which also works for directories.
        fs::File::open(path).unwrap().set_modified(t).unwrap();
    }

    fn set_age(path: &Path, age_secs: u64) {
        set_mtime(path, SystemTime::now() - Duration::from_secs(age_secs));
    }

    fn parses(path: &str, kind: u8) -> u64 {
        lock(file_cache()).get(&(PathBuf::from(path), kind)).map(|s| s.parses).unwrap_or(0)
    }

    fn dir_reads(path: &str, suffix: &'static str) -> u64 {
        lock(dir_cache()).get(&(PathBuf::from(path), suffix)).map(|s| s.reads).unwrap_or(0)
    }

    fn lines(items: &[Value]) -> String {
        items.iter().map(Value::to_string).collect::<Vec<_>>().join("\n")
    }

    fn me() -> u32 {
        std::process::id()
    }

    #[test]
    fn string_helpers_match_js() {
        assert_eq!(clean_short_title("  「<b>修复</b> 登录  问题」 ", "x", 28), "修复 登录 问题");
        assert_eq!(clean_short_title("", "进行中任务", 28), "进行中任务");
        assert_eq!(clean_short_title("abcdefghij", "x", 5), "abcd…");
        assert_eq!(clean_short_title("\"quoted\"", "x", 28), "quoted");
        assert_eq!(map_step_status("In_Progress"), "running");
        assert_eq!(map_step_status("completed"), "done");
        assert_eq!(map_step_status("needs_input"), "blocked");
        assert_eq!(map_step_status("whatever"), "pending");
        assert_eq!(u16_prefix("a😀b", 2), "a");
        assert_eq!(u16_prefix("a😀b", 3), "a😀");
        assert_eq!(u16_suffix("track-auto-abcdef1234", 8), "cdef1234");
        assert_eq!(u16_len("a😀"), 3);
        assert_eq!(node_basename("/Users/dev/billing-api/", None), "billing-api");
        assert_eq!(node_basename("/x/rollout-1.jsonl", Some(".jsonl")), "rollout-1");
        assert_eq!(node_join("/a//b/", "c"), "/a/b/c");
        assert_eq!(node_join("/a/b/../c", "d.json"), "/a/c/d.json");
        assert_eq!(js_str(&json!(3.0)), "3");
        assert_eq!(js_tpl(None), "undefined");
        assert_eq!(slice_end(5, -2.0), 3);
        assert_eq!(slice_end(5, 12.0), 5);
        assert_eq!(
            extract_user_request_text(&json!("pre <user_request>\n 做这个 \n</USER_REQUEST> post")),
            "做这个"
        );
    }

    #[test]
    fn ephemeral_paths() {
        assert!(is_ephemeral_temp_path("/private/var/folders/57/abc/T/tmp12345"));
        assert!(is_ephemeral_temp_path("/var/folders/x/y"));
        assert!(is_ephemeral_temp_path("/tmp/foo"));
        assert!(is_ephemeral_temp_path("/PRIVATE/TMP/foo"));
        assert!(is_ephemeral_temp_path("/Users/a/scratch-workspaces/b"));
        assert!(!is_ephemeral_temp_path("/tmp"));
        assert!(!is_ephemeral_temp_path("/Users/dev/tmp/project"));
        assert!(!is_ephemeral_temp_path(""));
    }

    #[test]
    fn lone_surrogates_do_not_drop_the_line() {
        let line = r#"{"message":{"role":"user","content":"bad \ud83d tail \\ud83d ok 😀"}}"#;
        assert!(serde_json::from_str::<Value>(line).is_err());
        let v = parse_json(line).unwrap();
        assert_eq!(v.at("message").s("content"), "bad \u{FFFD} tail \\ud83d ok 😀");
    }

    /// e2e test 14: only user prompts and tool-free assistant turns survive.
    #[test]
    fn conclusion_messages_skip_tool_turns() {
        let tmp = TempDir::new("concl");
        let body = lines(&[
            json!({"uuid":"u1","timestamp":"2026-12-07T01:00:00Z","message":{"role":"user","content":"Refactor auth middleware"}}),
            json!({"uuid":"a1","timestamp":"2026-12-07T01:00:05Z","message":{"id":"msg_tool_turn","role":"assistant","content":[
                {"type":"thinking","thinking":"Internal secret reasoning..."},
                {"type":"tool_use","id":"t1","name":"Read","input":{"file":"auth.ts"}}]}}),
            json!({"uuid":"u2","timestamp":"2026-12-07T01:00:06Z","message":{"role":"user","content":[
                {"type":"tool_result","tool_use_id":"t1","content":"file contents..."}]}}),
            json!({"uuid":"a2","timestamp":"2026-12-07T01:00:10Z","message":{"id":"msg_final","role":"assistant","content":[
                {"type":"thinking","thinking":"Final verification thought..."},
                {"type":"text","text":"Refactored auth.ts; tsc 0 err, 12/12 pass."}]}}),
        ]);
        let path = tmp.write("s.jsonl", body);
        let extracted = extract_conclusion_messages_from_claude_jsonl(&path, 10);
        let items = extracted.as_array().unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(
            items[0].to_string(),
            r#"{"externalId":"claude-u:u1","role":"user","content":"Refactor auth middleware","timestamp":"2026-12-07T01:00:00Z"}"#
        );
        assert_eq!(
            items[1].to_string(),
            r#"{"externalId":"claude-a:msg_final","role":"master","kind":"brief","content":"Refactored auth.ts; tsc 0 err, 12/12 pass.","timestamp":"2026-12-07T01:00:10Z"}"#
        );
        // `slice(-1)` keeps the last one only.
        assert_eq!(extract_conclusion_messages_from_claude_jsonl(&path, 1).as_array().unwrap().len(), 1);
        // Missing file → empty list, no panic.
        assert_eq!(extract_conclusion_messages_from_claude_jsonl(&tmp.path("nope.jsonl"), 16), json!([]));
    }

    #[test]
    fn claude_plan_and_streamed_assistant_dedupe() {
        let tmp = TempDir::new("plan");
        let body = lines(&[
            json!({"uuid":"u0","message":{"role":"user","content":"<system-reminder>noise</system-reminder>"}}),
            json!({"uuid":"u0b","message":{"role":"user","content":"<task-notification>\n<status>completed</status>\n</task-notification>"}}),
            json!({"uuid":"u1","message":{"role":"user","content":[{"type":"text","text":" 做一个 "},{"type":"text","text":"看板"}]}}),
            json!({"uuid":"a1","message":{"id":"m1","role":"assistant","model":"claude-fable-5-2","content":[{"type":"text","text":"短"}]}}),
            json!({"uuid":"a2","message":{"id":"m1","role":"assistant","content":[{"type":"text","text":"更长的结论"}]}}),
            json!({"uuid":"a3","message":{"id":"m2","role":"assistant","content":[
                {"type":"tool_use","id":"toolu_1","name":"TaskCreate","input":{"subject":"第一步"}},
                {"type":"tool_use","id":"toolu_2","name":"TaskCreate","input":{"description":"第二步"}},
                {"type":"tool_use","id":"toolu_3","name":"TaskUpdate","input":{"taskId":"toolu_1","status":"completed"}}]}}),
        ]);
        let path = tmp.write("p.jsonl", body);
        let plan = extract_plan_from_claude_jsonl(&path);
        assert_eq!(
            plan.to_string(),
            r#"{"steps":[{"title":"第一步","status":"done"},{"title":"第二步","status":"pending"}],"model":"claude-fable-5-2","lastUserPrompt":"做一个 看板"}"#
        );
        let msgs = conclusion_messages(&path, 16);
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0].content, "做一个\n看板");
        assert_eq!(msgs[1].external_id, "claude-a:m1");
        assert_eq!(msgs[1].content, "更长的结论");
        // Both views come from one parse of the tail.
        assert_eq!(parses(&path, KIND_CLAUDE_TAIL), 1);

        // TodoWrite replaces the TaskCreate-derived list.
        let more = format!(
            "{}\n{}\n",
            fs::read_to_string(&path).unwrap(),
            json!({"uuid":"a4","message":{"role":"assistant","content":[
                {"type":"tool_use","name":"TodoWrite","input":{"todos":[{"content":"并入主线","status":"completed"},{"title":"收尾","status":"in_progress"}]}}]}})
        );
        let path = tmp.write("p.jsonl", more);
        assert_eq!(
            extract_plan_from_claude_jsonl(&path).at("steps").to_string(),
            r#"[{"title":"并入主线","status":"done"},{"title":"收尾","status":"running"}]"#
        );
        assert_eq!(parses(&path, KIND_CLAUDE_TAIL), 2);
    }

    #[test]
    fn malformed_logs_never_panic() {
        let tmp = TempDir::new("garbage");
        let mut body: Vec<u8> = Vec::new();
        body.extend_from_slice(b"{\"type\":\"USER_INPUT\",\"source\":\"USER_EXPLICIT\",\"content\":\"hi\"}\n");
        body.extend_from_slice(b"null\n42\n\"str\"\n[1,2]\n{\"truncated\": \n");
        body.extend_from_slice(&[0xff, 0xfe, 0x80, b'\n']);
        body.extend_from_slice(b"{\"message\":null}\n{\"message\":\"x\"}\n{\"message\":{\"role\":5,\"content\":7}}\n");
        body.extend_from_slice(b"{\"type\":\"PLANNER_RESPONSE\",\"tool_calls\":[null,5,{\"name\":\"update_steps\",\"args\":{\"steps\":\"not json\"}}]}\n");
        body.extend_from_slice(b"{\"type\":\"response_item\",\"payload\":{\"type\":\"function_call\",\"name\":\"update_plan\",\"arguments\":\"{bad\"}}\n");
        body.extend_from_slice(b"{\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"user\",\"content\":[null,{\"text\":5}]}}\n");
        body.extend_from_slice(&vec![b'x'; 700 * 1024]);
        let path = tmp.write("junk.jsonl", &body);
        assert_eq!(extract_conclusion_messages_from_claude_jsonl(&path, 16), json!([]));
        assert_eq!(extract_plan_from_claude_jsonl(&path).at("steps"), &json!([]));
        // The 512 KB tail is one giant unparseable line, so nothing is extracted.
        let agy = parse_antigravity_transcript(&path, None);
        assert_eq!(agy.s("lastUserPrompt"), "hi");
        assert_eq!(agy.at("messages"), &json!([]));
        assert_eq!(parse_codex_rollout(&path, None), Value::Null);
        // Directories and empty files.
        assert_eq!(parse_antigravity_transcript(&tmp.0.to_string_lossy(), None), Value::Null);
        let empty = tmp.write("empty.jsonl", "");
        assert_eq!(parse_codex_rollout(&empty, None), Value::Null);

        // Real Codex rollouts carry the whole base prompt in line one (~30 KB): still parsed.
        let big_meta = json!({"type": "session_meta", "payload": {
            "id": "big-head", "cwd": "/Users/x/billing-api", "base_instructions": "p".repeat(30 * 1024)}});
        let big = tmp.write(
            "rollout-big.jsonl",
            format!(
                "{big_meta}\n{}\n",
                json!({"type": "response_item", "payload": {"type": "message", "role": "user",
                    "content": [{"text": "修复登录"}]}})
            ),
        );
        let parsed = parse_codex_rollout(&big, None);
        assert_eq!(parsed.s("sessionId"), "codex-big-head");
        assert_eq!(parsed.s("name"), "billing-api");
        assert_eq!(parsed.s("title"), "修复登录");
        // A first line beyond the cap is rejected rather than half-read.
        assert_eq!(read_first_line(Path::new(&big), 1024), "");
        assert_eq!(extract_plan_from_claude_jsonl(&empty).at("model"), &Value::Null);

        let small = tmp.write(
            "small.jsonl",
            b"{\"type\":\"USER_INPUT\",\"source\":\"USER_EXPLICIT\",\"content\":\"hi\"}\nnull\n\xff\xfe\n{\"type\":\"PLANNER_RESPONSE\",\"tool_calls\":[null,5,{\"name\":\"update_steps\",\"args\":{\"steps\":\"not json\"}}]}\n".as_slice(),
        );
        let agy = parse_antigravity_transcript(&small, None);
        assert_eq!(agy.s("status"), "busy");
        assert_eq!(agy.at("steps"), &json!([]));
        assert_eq!(agy.arr("messages").len(), 1);
    }

    #[test]
    fn only_the_tail_of_a_large_transcript_is_parsed() {
        let tmp = TempDir::new("tail");
        let mut body = String::new();
        body.push_str(&json!({"uuid":"old","timestamp":"2026-12-07T00:00:00Z","message":{"role":"user","content":"OLD PROMPT"}}).to_string());
        body.push('\n');
        let filler = json!({"uuid":"f","message":{"role":"assistant","content":[{"type":"tool_use","name":"Read","input":{"pad":"x".repeat(1000)}}]}}).to_string();
        while body.len() < 6 * 1024 * 1024 {
            body.push_str(&filler);
            body.push('\n');
        }
        body.push_str(&json!({"uuid":"new","timestamp":"2026-12-07T02:00:00Z","message":{"role":"user","content":"NEW PROMPT"}}).to_string());
        body.push('\n');
        let path = tmp.write("big.jsonl", body);
        let msgs = conclusion_messages(&path, 16);
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].content, "NEW PROMPT");
        assert_eq!(read_tail_text(Path::new(&path), MAX_TAIL_BYTES).len(), MAX_TAIL_BYTES as usize);
    }

    #[test]
    fn bulky_entries_do_not_push_the_conversation_out() {
        let tmp = TempDir::new("bulky");
        let line = |v: Value| v.to_string() + "\n";
        let shot = |id: &str| {
            line(json!({"type":"user","uuid":id,"message":{"role":"user","content":[
                {"type":"tool_result","tool_use_id":"t","content":[{"type":"image","source":{"type":"base64","data":"A".repeat(900 * 1024)}}]}]}}))
        };
        let mut body = line(json!({"type":"user","uuid":"p1","timestamp":"2026-12-07T00:00:00Z","message":{"role":"user","content":"fix it"}}));
        body += &line(json!({"type":"assistant","uuid":"a1","parentUuid":"p1","message":{"role":"assistant","id":"m1","content":[
            {"type":"tool_use","id":"t","name":"mcp__ccd_turn__update_plan","input":{"items":[{"content":"look","status":"in_progress"},{"content":"fix","status":"pending"}]}}]}}));
        for n in 0..3 {
            body += &shot(&format!("s{n}"));
        }
        let path = tmp.write("b.jsonl", body);
        assert_eq!(conclusion_messages(&path, 16)[0].content, "fix it");
        // Appended entries build on what was already read.
        let mut f = fs::File::options().append(true).open(&path).unwrap();
        use std::io::Write;
        f.write_all(line(json!({"type":"assistant","uuid":"a2","message":{"role":"assistant","id":"m2","content":[
            {"type":"tool_use","id":"t2","name":"mcp__ccd_turn__update_plan","input":{"advance":true}}]}})).as_bytes()).unwrap();
        drop(f);
        assert_eq!(
            extract_plan_from_claude_jsonl(&path).at("steps").to_string(),
            r#"[{"title":"look","status":"done"},{"title":"fix","status":"running"}]"#
        );
    }

    #[test]
    fn a_rewound_branch_is_left_out_and_answers_are_kept() {
        let raw = [
            json!({"type":"user","uuid":"p1","message":{"role":"user","content":"plan it"}}),
            json!({"type":"assistant","uuid":"a1","parentUuid":"p1","message":{"role":"assistant","id":"m1","content":[{"type":"text","text":"Here is what I understood"}]}}),
            json!({"type":"assistant","uuid":"a2","parentUuid":"a1","message":{"role":"assistant","id":"m1","content":[{"type":"tool_use","id":"q","name":"AskUserQuestion","input":{"questions":[{"question":"Which?"}]}}]}}),
            json!({"type":"user","uuid":"r1","parentUuid":"a2","toolUseResult":{"answers":{"Which?":"Both"}},"message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"q","content":"x"}]}}),
            json!({"type":"assistant","uuid":"a3","parentUuid":"r1","message":{"role":"assistant","id":"m2","content":[{"type":"text","text":"Start?"}]}}),
            json!({"type":"user","uuid":"p2","parentUuid":"a3","message":{"role":"user","content":"yes"}}),
            json!({"type":"assistant","uuid":"a4","parentUuid":"p2","message":{"role":"assistant","id":"m3","content":[{"type":"text","text":"reading"}]}}),
            json!({"type":"user","uuid":"p3","parentUuid":"a3","message":{"role":"user","content":"something else"}}),
            json!({"type":"user","uuid":"c1","parentUuid":"p3","message":{"role":"user","content":"This session is being continued from a previous conversation that ran out of context. The summary"}}),
        ]
        .iter()
        .map(|v| slim_claude_entry(v).unwrap().to_string())
        .collect::<Vec<_>>()
        .join("\n");
        let msg = |t: &str| Msg { external_id: t.into(), role: "user", kind: None, content: t.into(), timestamp: Some(json!(t)) };
        let shown = recent_files(
            vec![json!({"path":"/old","at":"2026-12-01T00:00:00Z"}), json!({"path":"/new","at":"2026-12-09T00:00:00Z"})],
            &[msg("2026-12-08T00:00:00Z")],
        );
        assert_eq!(shown.iter().map(|f| f.s("path")).collect::<Vec<_>>(), ["/new"]);

        let tail = parse_claude_tail(&raw);
        let texts: Vec<&str> = tail.conclusions.iter().map(|m| m.content.as_str()).collect();
        assert_eq!(texts, ["plan it", "Here is what I understood", "Which?\n→ Both", "Start?", "something else"]);
        assert_eq!(tail.rewound, ["claude-u:p2", "claude-a:m3"]);
        assert!(tail.question.is_null());
    }

    #[test]
    fn cache_reuses_unchanged_files_and_never_serves_stale_data() {
        let tmp = TempDir::new("cache");
        let line = |text: &str| {
            json!({"uuid":"u1","timestamp":"2026-12-07T01:00:00Z","message":{"role":"user","content":text}}).to_string() + "\n"
        };
        let path = tmp.write("c.jsonl", line("first"));
        let p = Path::new(&path);
        assert_eq!(conclusion_messages(&path, 16)[0].content, "first");
        for _ in 0..5 {
            assert_eq!(conclusion_messages(&path, 16)[0].content, "first");
            let _ = extract_plan_from_claude_jsonl(&path);
        }
        assert_eq!(parses(&path, KIND_CLAUDE_TAIL), 1, "unchanged file must be parsed once");

        // Same size, different mtime → re-parsed.
        let old_mtime = fs::metadata(p).unwrap().modified().unwrap();
        fs::write(p, line("third")).unwrap();
        set_mtime(p, old_mtime + Duration::from_millis(1));
        assert_eq!(conclusion_messages(&path, 16)[0].content, "third");
        assert_eq!(parses(&path, KIND_CLAUDE_TAIL), 2);

        // Same mtime, different size → re-parsed.
        let keep = fs::metadata(p).unwrap().modified().unwrap();
        fs::write(p, line("a longer second prompt")).unwrap();
        set_mtime(p, keep);
        assert_eq!(conclusion_messages(&path, 16)[0].content, "a longer second prompt");
        assert_eq!(parses(&path, KIND_CLAUDE_TAIL), 3);

        // Appending (the normal case) → re-parsed and both lines visible.
        let mut f = fs::File::options().append(true).open(p).unwrap();
        use std::io::Write;
        f.write_all(
            (json!({"uuid":"u2","timestamp":"2026-12-07T01:01:00Z","message":{"role":"user","content":"appended"}}).to_string() + "\n")
                .as_bytes(),
        )
        .unwrap();
        drop(f);
        let msgs = conclusion_messages(&path, 16);
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[1].content, "appended");

        // A just-written file is "racy": rewriting it with the same size AND the same mtime is
        // still noticed, because entries that young are never trusted.
        let racy = tmp.path("racy.jsonl");
        let rp = Path::new(&racy);
        fs::write(rp, line("AAAA")).unwrap();
        let stamp = fs::metadata(rp).unwrap().modified().unwrap();
        assert_eq!(conclusion_messages(&racy, 16)[0].content, "AAAA");
        fs::write(rp, line("BBBB")).unwrap();
        set_mtime(rp, stamp);
        assert_eq!(fs::metadata(rp).unwrap().modified().unwrap(), stamp);
        assert_eq!(conclusion_messages(&racy, 16)[0].content, "BBBB");

        // Deleting the file evicts the entry (immediately on access, and via prune otherwise).
        fs::remove_file(p).unwrap();
        assert!(conclusion_messages(&path, 16).is_empty());
        assert_eq!(parses(&path, KIND_CLAUDE_TAIL), 0);
        let other = tmp.write("gone.jsonl", line("x"));
        assert_eq!(conclusion_messages(&other, 16).len(), 1);
        assert_eq!(parses(&other, KIND_CLAUDE_TAIL), 1);
        fs::remove_file(&other).unwrap();
        prune_caches(true);
        assert_eq!(parses(&other, KIND_CLAUDE_TAIL), 0);
    }

    fn claude_fixture(tmp: &TempDir) -> (String, String) {
        let sess = tmp.mkdir("sessions");
        let proj = tmp.mkdir("projects");
        let now = now_ms();
        tmp.write(
            "sessions/s1.json",
            json!({"sessionId":"sid-alpha-111","pid":me(),"cwd":"/work/alpha","status":"idle","updatedAt":now}).to_string(),
        );
        tmp.write(
            "sessions/s2.json",
            json!({"sessionId":"sid-beta-222","pid":me(),"cwd":"/work/beta","status":"running","updatedAt":now - 1000}).to_string(),
        );
        tmp.write(
            "projects/sid-alpha-111.jsonl",
            json!({"uuid":"a1","timestamp":iso_from_ms(now),"message":{"id":"ma1","role":"assistant","content":[{"type":"text","text":"Alpha final conclusion"}]}}).to_string() + "\n",
        );
        tmp.write(
            "projects/nested/deeper/sid-beta-222.jsonl",
            json!({"uuid":"b1","timestamp":iso_from_ms(now),"message":{"id":"mb1","role":"assistant","content":[{"type":"text","text":"Beta final conclusion"}]}}).to_string() + "\n",
        );
        set_age(Path::new(&sess), 10);
        set_age(Path::new(&proj), 10);
        set_age(Path::new(&tmp.path("projects/nested")), 10);
        set_age(Path::new(&tmp.path("projects/nested/deeper")), 10);
        (sess, proj)
    }

    #[test]
    fn claude_session_listing() {
        let tmp = TempDir::new("list");
        let (sess, proj) = claude_fixture(&tmp);
        let now = now_ms();
        // Dead + stale (>24h) is dropped; dead + recent is kept; ephemeral is filtered;
        // malformed and id-less files are ignored; a duplicate id keeps the newer record.
        tmp.write("sessions/dead-old.json", json!({"sessionId":"dead-old","pid":1,"updatedAt":now - 25 * 3_600_000}).to_string());
        tmp.write("sessions/dead-new.json", json!({"sessionId":"dead-new","pid":"nope","startedAt":now - 3_600_000,"kind":"sdk","name":"worker"}).to_string());
        tmp.write("sessions/tmp.json", json!({"sessionId":"tmp-noise","pid":me(),"cwd":"/private/tmp/x","updatedAt":now}).to_string());
        tmp.write("sessions/broken.json", "{\"sessionId\": ");
        tmp.write("sessions/noid.json", "{\"pid\": 5}");
        tmp.write("sessions/binary.json", [0xffu8, 0x00, 0x12]);
        tmp.write("sessions/ignored.txt", json!({"sessionId":"txt","pid":me()}).to_string());
        tmp.write("sessions/s1-dup.json", json!({"sessionId":"sid-alpha-111","pid":me(),"cwd":"/work/alpha2","status":"idle","updatedAt":now + 5}).to_string());
        set_age(Path::new(&sess), 10);

        let opts = json!({"sessionsDir": sess, "projectsDir": proj});
        let list = list_active_claude_sessions(&opts);
        let ids: Vec<&str> = list.as_array().unwrap().iter().map(|s| s.s("sessionId")).collect();
        // alive first; busy/running before idle; then newest first; dead last.
        assert_eq!(ids, ["sid-beta-222", "sid-alpha-111", "dead-new"]);
        let beta = &list[0];
        assert_eq!(beta.s("jsonlPath"), tmp.path("projects/nested/deeper/sid-beta-222.jsonl"));
        let keys: Vec<&String> = beta.as_object().unwrap().keys().collect();
        assert_eq!(keys, ["provider", "sessionId", "cwd", "status", "alive", "updatedAt", "jsonlPath"]);
        assert_eq!(list[1].s("cwd"), "/work/alpha2");
        assert_eq!(list[1].s("updatedAt"), iso_from_ms(now + 5));
        let dead = &list[2];
        assert_eq!(dead.at("alive"), &json!(false));
        assert_eq!(dead.s("status"), "idle");
        assert_eq!(dead.s("kind"), "sdk");
        assert_eq!(dead.at("jsonlPath"), &Value::Null);

        let with_tmp = list_active_claude_sessions(&json!({"sessionsDir": sess, "projectsDir": proj, "includeEphemeral": true, "maxSessions": 1}));
        assert_eq!(with_tmp.as_array().unwrap().len(), 1);
        assert_eq!(find_active_claude_session(&opts).s("sessionId"), "sid-beta-222");
        assert_eq!(list_active_claude_sessions(&json!({"sessionsDir": null})), json!([]));
        assert_eq!(list_active_claude_sessions(&json!({"sessionsDir": tmp.path("missing")})), json!([]));
        assert_eq!(find_active_claude_session(&json!({"sessionsDir": tmp.path("missing")})), Value::Null);

        // Second listing: no directory re-read, no file re-parse.
        let reads = dir_reads(&sess, ".json");
        let meta_parses = parses(&tmp.path("sessions/s1.json"), KIND_CLAUDE_META);
        let _ = list_active_claude_sessions(&opts);
        assert_eq!(dir_reads(&sess, ".json"), reads);
        assert_eq!(parses(&tmp.path("sessions/s1.json"), KIND_CLAUDE_META), meta_parses);

        // A status flip of identical size is picked up through the mtime.
        let s1 = tmp.path("sessions/s1-dup.json");
        fs::write(&s1, json!({"sessionId":"sid-alpha-111","pid":me(),"cwd":"/work/alpha2","status":"busy","updatedAt":now + 5}).to_string()).unwrap();
        set_age(Path::new(&s1), 5);
        let list = list_active_claude_sessions(&opts);
        assert_eq!(list[0].s("sessionId"), "sid-alpha-111");
        assert_eq!(list[0].s("status"), "busy");

        // A new transcript appearing in a cached directory is found (directory mtime moved).
        tmp.write("sessions/s3.json", json!({"sessionId":"sid-gamma","pid":me(),"status":"idle","updatedAt":now - 50_000}).to_string());
        set_age(Path::new(&sess), 4);
        let list = list_active_claude_sessions(&opts);
        let gamma = list.as_array().unwrap().iter().find(|s| s.s("sessionId") == "sid-gamma").unwrap();
        assert_eq!(gamma.at("jsonlPath"), &Value::Null);
        tmp.write("projects/nested/sid-gamma.jsonl", "{}\n");
        set_age(Path::new(&tmp.path("projects/nested")), 3);
        let list = list_active_claude_sessions(&opts);
        let gamma = list.as_array().unwrap().iter().find(|s| s.s("sessionId") == "sid-gamma").unwrap();
        assert_eq!(gamma.s("jsonlPath"), tmp.path("projects/nested/sid-gamma.jsonl"));
    }

    /// e2e test 18: each live Claude session binds to its own track, messages do not cross.
    #[test]
    fn multi_session_sync_binds_each_session_to_its_own_track() {
        let tmp = TempDir::new("multi");
        let (sess, proj) = claude_fixture(&tmp);
        let now_iso = iso_from_ms(now_ms());
        let mut store = Store::in_memory(json!({
            "agents": [
                {"id":"m1","name":"Claude · alpha","role":"master","cwd":"/work/alpha"},
                {"id":"m2","name":"Claude · beta","role":"master","cwd":"/work/beta"},
            ],
            "tracks": [
                {"id":"tr-alpha","status":"running","ownerAgentId":"m1","cwd":"/work/alpha","updatedAt":now_iso},
                {"id":"tr-beta","status":"running","ownerAgentId":"m2","cwd":"/work/beta","updatedAt":now_iso},
            ],
            "masterMessages": [],
        }));
        let rx = store.subscribe();
        let opts = json!({"sessionsDir": sess, "projectsDir": proj});
        let res = sync_harness_session_into_store(&mut store, &opts);
        assert_eq!(res.at("synced"), &json!(true));
        assert_eq!(res.at("changed"), &json!(true));
        assert_eq!(res.at("count"), &json!(2));
        let state = &store.state;
        assert_eq!(state.arr("tracks")[0].s("sessionId"), "sid-alpha-111");
        assert_eq!(state.arr("tracks")[1].s("sessionId"), "sid-beta-222");
        assert_eq!(state.arr("agents")[0].s("sessionId"), "sid-alpha-111");
        // Custom Claude dirs only → no auto-created tracks.
        assert_eq!(state.arr("tracks").len(), 2);
        let for_track = |id: &str| -> Vec<&Value> {
            state.arr("masterMessages").iter().filter(|m| m.s("relatedTrackId") == id).collect()
        };
        let alpha = for_track("tr-alpha");
        let beta = for_track("tr-beta");
        assert_eq!(alpha.len(), 1);
        assert_eq!(alpha[0].s("content"), "Alpha final conclusion");
        assert_eq!(beta.len(), 1);
        assert_eq!(beta[0].s("content"), "Beta final conclusion");
        assert_eq!(beta[0].s("externalId"), "sid-beta-222:claude-a:mb1");
        let keys: Vec<&String> = beta[0].as_object().unwrap().keys().collect();
        assert_eq!(
            keys,
            ["id", "externalId", "source", "sessionId", "relatedTrackId", "role", "kind", "content", "timestamp"]
        );
        // The running session is listed first and is the primary harness session.
        assert_eq!(state.at("harnessSession").s("sessionId"), "sid-beta-222");
        assert_eq!(
            state.arr("tracks")[1].at("harnessSession").to_string(),
            state.arr("harnessSessions")[0].to_string()
        );
        assert_eq!(rx.try_iter().count(), 1, "one broadcast for the tick that changed things");

        // No-op ticks: nothing changes, nothing is broadcast, nothing is re-read.
        let snapshot = store.state.to_string();
        let tail_parses = parses(&tmp.path("projects/sid-alpha-111.jsonl"), KIND_CLAUDE_TAIL);
        let reads = dir_reads(&proj, ".jsonl");
        for _ in 0..3 {
            let res = sync_harness_session_into_store(&mut store, &opts);
            assert_eq!(res.at("changed"), &json!(false));
            assert_eq!(res.at("count"), &json!(2));
        }
        assert_eq!(store.state.to_string(), snapshot);
        assert_eq!(rx.try_iter().count(), 0, "idle ticks must not broadcast");
        assert_eq!(parses(&tmp.path("projects/sid-alpha-111.jsonl"), KIND_CLAUDE_TAIL), tail_parses);
        assert_eq!(dir_reads(&proj, ".jsonl"), reads);

        // A new conclusion appended to one transcript shows up on the next tick only for its track.
        let alpha_log = tmp.path("projects/sid-alpha-111.jsonl");
        let mut body = fs::read_to_string(&alpha_log).unwrap();
        body.push_str(&(json!({"uuid":"a2","timestamp":iso_from_ms(now_ms() + 600_000),"message":{"id":"ma2","role":"assistant","content":[{"type":"text","text":"Alpha follow-up"}]}}).to_string() + "\n"));
        tmp.write_aged("projects/sid-alpha-111.jsonl", body, 5);
        let res = sync_harness_session_into_store(&mut store, &opts);
        assert_eq!(res.at("changed"), &json!(true));
        assert_eq!(rx.try_iter().count(), 1);
        let contents: Vec<&str> = store.state.arr("masterMessages").iter().map(|m| m.s("content")).collect();
        assert_eq!(contents, ["Beta final conclusion", "Alpha final conclusion", "Alpha follow-up"]);

        // Both exited: read once more and shown as closed, nothing said is lost.
        let empty = tmp.mkdir("empty-sessions");
        let gone = json!({"sessionsDir": empty, "projectsDir": proj});
        assert_eq!(sync_harness_session_into_store(&mut store, &gone).at("count"), &json!(2));
        assert!(store.state.arr("tracks").iter().all(|t| t.at("harnessSession").s("status") == "idle" && !t.at("harnessSession").t("alive")));
        // (An earlier answer of the same round gives way to the newest one, as on any tick.)
        let contents: Vec<&str> = store.state.arr("masterMessages").iter().map(|m| m.s("content")).collect();
        assert_eq!(contents, ["Beta final conclusion", "Alpha follow-up"]);
        // After that there are no sessions at all → not synced, state untouched.
        let settled = store.state.to_string();
        let res = sync_harness_session_into_store(&mut store, &gone);
        assert_eq!(res.to_string(), r#"{"synced":false,"changed":false,"count":0}"#);
        assert_eq!(store.state.to_string(), settled);
    }

    fn discovery_fixture(tmp: &TempDir) -> Value {
        let now = now_ms();
        let iso_now = iso_from_ms(now);
        tmp.write(
            "claude-sessions/real.json",
            json!({"sessionId":"claude-real-1","pid":me(),"cwd":"/Users/dev/hospoloop","kind":"interactive","name":"HospoLoop 语音下单","status":"busy","updatedAt":now}).to_string(),
        );
        tmp.write(
            "claude-sessions/tmp-worker.json",
            json!({"sessionId":"claude-tmp-noise","pid":me(),"cwd":"/private/var/folders/57/abc/T/tmp12345","kind":"interactive","name":"tmp12345","status":"busy","updatedAt":now}).to_string(),
        );
        tmp.write(
            "claude-projects/claude-real-1.jsonl",
            lines(&[
                json!({"uuid":"c1","timestamp":iso_now,"message":{"id":"cm1","role":"assistant","model":"claude-fable-5-2","content":[
                    {"type":"tool_use","id":"tw1","name":"TodoWrite","input":{"todos":[
                        {"content":"并入主线","status":"completed"},
                        {"content":"回归验证","status":"in_progress"}]}}]}}),
            ]) + "\n",
        );
        tmp.write(
            "agy-brain/conv-main-001/.system_generated/logs/transcript.jsonl",
            lines(&[
                json!({"step_index":1,"source":"USER_EXPLICIT","type":"USER_INPUT","created_at":iso_now,"content":"<USER_REQUEST>\n自动同步任务进度\n</USER_REQUEST>"}),
                json!({"step_index":2,"source":"MODEL","type":"PLANNER_RESPONSE","created_at":iso_now,"model":"gemini-4-neon-high","tool_calls":[
                    {"name":"update_steps","args":{"steps": json!([
                        {"title":"分析日志结构","status":"done"},
                        {"title":"实现零提示自动发现","status":"in_progress"}]).to_string()}}]}),
            ]) + "\n",
        );
        tmp.write(
            "agy-brain/conv-sub-002/.system_generated/logs/transcript.jsonl",
            json!({"step_index":1,"source":"AGENT","type":"SYSTEM_MESSAGE","created_at":iso_now,"content":"Subagent task prompt"}).to_string() + "\n",
        );
        tmp.write(
            "codex-sessions/2026/12/11/rollout-main.jsonl",
            lines(&[
                json!({"timestamp":iso_now,"ordinal":0,"type":"session_meta","payload":{"id":"codex-main-99","cwd":"/Users/dev/billing-api"}}),
                json!({"timestamp":iso_now,"ordinal":1,"type":"response_item","payload":{"type":"function_call","name":"update_plan","arguments": json!({"plan":[
                    {"step":"Fix webhook signature","status":"completed"},
                    {"step":"Run regression tests","status":"in_progress"}]}).to_string()}}),
                json!({"timestamp":iso_now,"ordinal":2,"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"<environment_context>ignored</environment_context>"}]}}),
                json!({"timestamp":iso_now,"ordinal":3,"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"修复 webhook 签名"}]}}),
                json!({"timestamp":iso_now,"ordinal":4,"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"已修复，测试中"}]}}),
            ]) + "\n",
        );
        tmp.write(
            "codex-sessions/2026/12/11/rollout-sub.jsonl",
            json!({"timestamp":iso_now,"ordinal":0,"type":"session_meta","payload":{"id":"codex-sub-1","parent_thread_id":"codex-main-99","cwd":"/Users/dev/billing-api"}}).to_string() + "\n",
        );
        for rel in [
            "claude-sessions",
            "claude-projects",
            "agy-brain",
            "codex-sessions",
            "codex-sessions/2026",
            "codex-sessions/2026/12",
            "codex-sessions/2026/12/11",
        ] {
            set_age(Path::new(&tmp.path(rel)), 10);
        }
        json!({
            "sessionsDir": tmp.path("claude-sessions"),
            "projectsDir": tmp.path("claude-projects"),
            "brainDir": tmp.path("agy-brain"),
            "codexSessionsDir": tmp.path("codex-sessions"),
            "autoCreateTracks": true,
        })
    }

    #[test]
    fn masters_and_sub_agents_show_the_models_their_logs_name() {
        let tmp = TempDir::new("real-models");
        let opts = discovery_fixture(&tmp);
        let iso_now = iso_from_ms(now_ms());
        // Codex: the main rollout and its child each name their model in `turn_context`.
        let main = tmp.path("codex-sessions/2026/12/11/rollout-main.jsonl");
        let mut body = fs::read_to_string(&main).unwrap();
        body += &(json!({"timestamp":iso_now,"type":"turn_context","payload":{"model":"gpt-6.2-sol"}}).to_string() + "\n");
        fs::write(&main, body).unwrap();
        tmp.write(
            "codex-sessions/2026/12/11/rollout-sub.jsonl",
            lines(&[
                json!({"timestamp":iso_now,"type":"session_meta","payload":{"id":"codex-sub-1","parent_thread_id":"codex-main-99","agent_nickname":"Bacon"}}),
                json!({"timestamp":iso_now,"type":"turn_context","payload":{"model":"gpt-6.2-mini"}}),
            ]) + "\n",
        );
        // Claude: one running sub-agent (its last reply names haiku) and one already finished.
        tmp.write(
            "claude-projects/claude-real-1/subagents/agent-run1.jsonl",
            lines(&[
                json!({"message":{"role":"assistant","model":"claude-opus-5-5","content":[]}}),
                json!({"message":{"role":"assistant","model":"claude-haiku-5-5","content":[]}}),
            ]) + "\n",
        );
        tmp.write(
            "claude-projects/claude-real-1/subagents/agent-run1.meta.json",
            json!({"description":"核对接口文档","model":"claude-fable-5-2"}).to_string(),
        );
        tmp.write("claude-projects/claude-real-1/subagents/agent-old1.jsonl", "{}\n");
        tmp.write(
            "claude-projects/claude-real-1/subagents/agent-old1.meta.json",
            json!({"description":"早已结束","finished":true}).to_string(),
        );

        // Antigravity: a parent conversation, a sub-agent it invoked (names its parent in its
        // first message) and a swarm worker (only the parent's log links the two).
        let parent = "11111111-2222-4333-8444-555555555555";
        let invoked = "aaaaaaaa-2222-4333-8444-555555555555";
        let worker = "bbbbbbbb-2222-4333-8444-555555555555";
        let log = |id: &str| format!("agy-brain/{id}/.system_generated/logs/transcript.jsonl");
        tmp.write(
            &log(parent),
            lines(&[
                json!({"step_index":1,"source":"USER_EXPLICIT","type":"USER_INPUT","created_at":iso_now,"content":"<USER_REQUEST>\n审计登录流程\n</USER_REQUEST>"}),
                json!({"step_index":2,"source":"MODEL","type":"PLANNER_RESPONSE","created_at":iso_now,"model":"gemini-4-neon-high","tool_calls":[{"name":"swarm","args":{"action":"\"add\""}}]}),
                json!({"step_index":3,"source":"MODEL","type":"GENERIC","created_at":iso_now,"content": format!("{{\"status\":\"added\",\"name\":\"opus-parent\",\"model\":\"claude-opus-5-5-medium\",\"conversation_id\":\"{worker}\"}}")}),
            ]) + "\n",
        );
        tmp.write(
            &log(invoked),
            lines(&[
                json!({"step_index":0,"source":"SYSTEM","type":"SYSTEM_MESSAGE","created_at":iso_now,"content": format!("<SYSTEM_MESSAGE>\n[Message] timestamp=2026-11-29T18:22:19Z sender={parent} priority=MESSAGE_PRIORITY_HIGH content=审计会话稳定性\n细节略\n</SYSTEM_MESSAGE>")}),
                json!({"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","created_at":iso_now,"model":"gemini-4-hydrogen-medium"}),
            ]) + "\n",
        );
        tmp.write(
            &log(worker),
            lines(&[
                json!({"step_index":0,"source":"SYSTEM","type":"SYSTEM_MESSAGE","created_at":iso_now,"content":"<SYSTEM_MESSAGE>\n[Message] sender=system priority=MESSAGE_PRIORITY_HIGH content=[swarm] new board message #1\n</SYSTEM_MESSAGE>"}),
                json!({"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","created_at":iso_now,"model":"claude-opus-5-5-medium"}),
            ]) + "\n",
        );

        let mut store = Store::in_memory(json!({
            "milestones": [], "epics": [], "agents": [], "tracks": [], "tasks": [], "masterMessages": [],
        }));
        sync_harness_session_into_store(&mut store, &opts);
        let agy_subs: Vec<(String, String, String)> = store
            .state
            .arr("agents")
            .iter()
            .filter(|a| a.s("realSubOf") == format!("agy-{parent}"))
            .map(|a| (a.s("name").to_string(), a.s("model").to_string(), a.s("status").to_string()))
            .collect();
        assert_eq!(
            agy_subs,
            [
                ("审计会话稳定性".to_string(), "gemini-4-hydrogen-medium".to_string(), "working".to_string()),
                ("opus-parent".to_string(), "claude-opus-5-5-medium".to_string(), "working".to_string()),
            ]
        );
        let agent = |state: &Value, id: &str| state.arr("agents").iter().find(|a| a.s("id") == id).cloned().unwrap();
        let subs = |state: &Value| -> Vec<Value> {
            state.arr("agents").iter().filter(|a| a.s("role") == "sub").cloned().collect()
        };
        let codex_master = agent(&store.state, "agent-auto-codex-codexcodex");
        assert_eq!(codex_master.s("model"), "gpt-6.2-sol");
        let found = subs(&store.state);
        assert_eq!(found.len(), 4, "the finished Claude sub-agent is never listed");
        let claude_sub = agent(&store.state, "agent-real-claude-agentrun1");
        assert_eq!(claude_sub.s("name"), "核对接口文档");
        assert_eq!(claude_sub.s("model"), "claude-haiku-5-5");
        assert_eq!(claude_sub.s("status"), "working");
        assert_eq!(claude_sub.s("ownerMasterId"), "agent-auto-claude-claudereal");
        let codex_sub = agent(&store.state, "agent-real-codex-codexsub1");
        assert_eq!(codex_sub.s("name"), "Bacon");
        assert_eq!(codex_sub.s("model"), "gpt-6.2-mini");
        assert_eq!(codex_sub.s("ownerMasterId"), "agent-auto-codex-codexcodex");

        // A master that registered itself with a made-up model name is corrected from the log.
        for a in store.state.arr_mut("agents").iter_mut() {
            if a.s("id") == "agent-auto-codex-codexcodex" {
                a.set("model", "GPT-6");
                a.set("autoSynced", false);
            }
        }
        // The Claude sub-agent finishes: it moves to the closed list.
        tmp.write(
            "claude-projects/claude-real-1/subagents/agent-run1.meta.json",
            json!({"description":"核对接口文档","finished":true}).to_string(),
        );
        sync_harness_session_into_store(&mut store, &opts);
        assert_eq!(agent(&store.state, "agent-auto-codex-codexcodex").s("model"), "gpt-6.2-sol");
        let claude_sub = agent(&store.state, "agent-real-claude-agentrun1");
        assert_eq!(claude_sub.s("lifecycle"), "closed");
        assert_eq!(claude_sub.s("status"), "idle");
        assert_eq!(agent(&store.state, "agent-real-codex-codexsub1").s("lifecycle"), "active");
    }

    /// e2e test 19: zero-prompt discovery of all three providers, noise filtered.
    #[test]
    fn two_codex_sessions_with_the_same_start_keep_their_own_bookmarks() {
        let a = "codex-01a284f9-7a50-7df1-95db-5acc1d07109c";
        let b = "codex-01a2883f-e5fd-7911-9fb2-35fe4abc74c8";
        // What an older version left behind: both sessions under one name.
        let mut state = json!({
            "agents": [
                {"id": "agent-auto-codex-codex01a28", "role": "master", "sessionId": a},
                {"id": "agent-auto-codex-codex01a28", "role": "master", "sessionId": b},
            ],
            "tracks": [
                {"id": "track-auto-codex01a28", "ownerAgentId": "agent-auto-codex-codex01a28", "sessionId": a},
                {"id": "track-auto-codex01a28", "ownerAgentId": "agent-auto-codex-codex01a28", "sessionId": b},
            ],
            "masterMessages": [
                {"externalId": "codex-01:codex-u:1", "sessionId": b, "relatedTrackId": "track-auto-codex01a28"},
            ],
        });
        assert!(split_colliding_auto_ids(&mut state));
        let agents: Vec<&str> = state.arr("agents").iter().map(|x| x.s("id")).collect();
        assert_eq!(agents, ["agent-auto-codex-codex01a28", "agent-auto-codex-codex01a2883fe5fd79119fb235fe4abc74c8"]);
        let tracks: Vec<(&str, &str)> = state.arr("tracks").iter().map(|x| (x.s("id"), x.s("ownerAgentId"))).collect();
        assert_eq!(
            tracks,
            [
                ("track-auto-codex01a28", "agent-auto-codex-codex01a28"),
                ("track-auto-codex01a2883fe5fd79119fb235fe4abc74c8", "agent-auto-codex-codex01a2883fe5fd79119fb235fe4abc74c8"),
            ]
        );
        assert_eq!(state.arr("masterMessages")[0].s("relatedTrackId"), "track-auto-codex01a2883fe5fd79119fb235fe4abc74c8");
        assert!(!split_colliding_auto_ids(&mut state), "a second pass changes nothing");

        // A new session whose start is already taken gets its whole id.
        let mut fresh = json!({"agents": [{"id": "agent-auto-codex-codex01a28", "sessionId": a}], "tracks": []});
        assert_eq!(auto_short_id(&fresh, b), "codex01a2883fe5fd79119fb235fe4abc74c8");
        assert_eq!(auto_short_id(&fresh, a), "codex01a28");
        fresh.set("agents", json!([]));
        assert_eq!(auto_short_id(&fresh, b), "codex01a28");

        // Messages are told apart by the whole session id; old ids still count for their own session.
        assert_eq!(scoped_message_id(b, "codex-u:1"), format!("{b}:codex-u:1"));
        assert_eq!(legacy_scoped_message_id(b, "codex-u:1"), "codex-01:codex-u:1");
    }

    #[test]
    fn passive_auto_discovery_of_three_providers() {
        let tmp = TempDir::new("auto");
        let opts = discovery_fixture(&tmp);
        let mut store = Store::in_memory(json!({
            "milestones": [], "epics": [], "agents": [], "tracks": [], "tasks": [], "masterMessages": [],
        }));
        let rx = store.subscribe();
        let res = sync_harness_session_into_store(&mut store, &opts);
        assert_eq!(res.at("synced"), &json!(true));
        assert_eq!(res.at("count"), &json!(3));
        let state = &store.state;
        assert_eq!(state.arr("tracks").len(), 3);
        assert_eq!(state.arr("agents").iter().filter(|a| a.s("role") == "master").count(), 3);
        let task = |title: &str| state.arr("tasks").iter().find(|t| t.s("title") == title);
        assert_eq!(task("并入主线").unwrap().s("status"), "done");
        assert_eq!(task("实现零提示自动发现").unwrap().s("status"), "running");
        assert_eq!(task("Fix webhook signature").unwrap().s("status"), "done");
        assert!(!state.arr("tracks").iter().any(|t| t.s("sessionId").contains("tmp-noise")));
        assert!(!state.arr("tracks").iter().any(|t| t.s("sessionId").contains("sub")));

        // Order: Antigravity, Claude, Codex; ids and shapes as the JS builds them.
        let ids: Vec<&str> = state.arr("tracks").iter().map(|t| t.s("id")).collect();
        assert_eq!(ids, ["track-auto-agyconvmai", "track-auto-claudereal", "track-auto-codexcodex"]);
        let agy_track = &state.arr("tracks")[0];
        let keys: Vec<&String> = agy_track.as_object().unwrap().keys().collect();
        assert_eq!(
            keys,
            ["id", "epicId", "lineageId", "version", "code", "title", "description", "status", "ownerAgentId",
             "sessionId", "sessionKey", "autoSynced", "createdAt", "updatedAt", "logs", "harnessSession"]
        );
        assert_eq!(agy_track.s("title"), "自动同步任务进度");
        assert_eq!(agy_track.s("description"), "自动发现的 antigravity 实时会话（无需手动调用 MCP）");
        assert_eq!(agy_track.s("status"), "running");
        assert_eq!(agy_track.s("code"), "T1");
        assert_eq!(agy_track.s("epicId"), "epic-auto");
        assert_eq!(state.arr("milestones")[0].to_string(), r#"{"id":"ms-auto","code":"M1","title":"自动同步主线","order":1,"status":"active"}"#);
        assert_eq!(state.arr("epics")[0].to_string(), r#"{"id":"epic-auto","milestoneId":"ms-auto","code":"E1","title":"多端并发会话","order":1}"#);

        let mut claude_master = state.arr("agents")[1].clone();
        assert!(claude_master.t("lastActivityAt"), "the master carries when its session last wrote");
        claude_master.as_object_mut().unwrap().remove("lastActivityAt");
        assert_eq!(
            claude_master.to_string(),
            r##"{"id":"agent-auto-claude-claudereal","name":"Claude · HospoLoop 语音下单","role":"master","title":"Claude 自动同步主控","tier":"architect","model":"claude-fable-5-2","status":"working","lifecycle":"active","sessionId":"claude-real-1","sessionKey":"auto:claude-real-1","cwd":"/Users/dev/hospoloop","avatarColor":"#a855f7","autoSynced":true}"##
        );
        let codex_master = &state.arr("agents")[2];
        assert_eq!(codex_master.s("name"), "Codex · billing-api");
        assert_eq!(codex_master.s("model"), "gpt-5.4-codex");
        assert_eq!(codex_master.s("avatarColor"), "#3b82f6");
        let codex_track = &state.arr("tracks")[2];
        assert_eq!(codex_track.s("title"), "修复 webhook 签名");
        assert_eq!(codex_track.s("cwd"), "/Users/dev/billing-api");
        assert_eq!(codex_track.s("sessionId"), "codex-codex-main-99");

        let first_task = &state.arr("tasks")[0];
        let keys: Vec<&String> = first_task.as_object().unwrap().keys().collect();
        assert_eq!(
            keys,
            ["id", "trackId", "title", "detail", "status", "progress", "assignedAgentId", "order", "createdAt", "updatedAt", "completedAt"]
        );
        assert_eq!(first_task.s("id"), "task-auto-yconvmai-1");
        assert_eq!(first_task.at("progress"), &json!(100));
        // A step in progress has no invented percentage.
        assert_eq!(state.arr("tasks")[1].at("progress"), &json!(0));
        assert!(state.arr("tasks")[1].get("startedAt").is_some());

        // Messages from every provider, scoped ids.
        let ext: Vec<&str> = state.arr("masterMessages").iter().map(|m| m.s("externalId")).collect();
        assert_eq!(ext, ["agy-conv-main-001:agy-u:1", "codex-codex-main-99:codex-u:3", "codex-codex-main-99:codex-a:4"]);
        assert!(state.arr("masterMessages")[0].get("kind").is_none());
        assert_eq!(state.arr("masterMessages")[2].s("kind"), "brief");
        assert_eq!(rx.try_iter().count(), 1);

        // Idle ticks afterwards are silent and leave the state byte-identical.
        let snapshot = store.state.to_string();
        for _ in 0..3 {
            let res = sync_harness_session_into_store(&mut store, &opts);
            assert_eq!(res.at("changed"), &json!(false), "state diff: {}", store.state);
        }
        assert_eq!(store.state.to_string(), snapshot);
        assert_eq!(rx.try_iter().count(), 0);
        let agy_log = tmp.path("agy-brain/conv-main-001/.system_generated/logs/transcript.jsonl");
        let codex_log = tmp.path("codex-sessions/2026/12/11/rollout-main.jsonl");
        assert_eq!(parses(&agy_log, KIND_AGY), 1);
        assert_eq!(parses(&codex_log, KIND_CODEX), 1);

        // Steps advancing in the Codex rollout replace that track's tasks only.
        let mut body = fs::read_to_string(&codex_log).unwrap();
        body.push_str(&(json!({"timestamp":iso_from_ms(now_ms()),"ordinal":5,"type":"response_item","payload":{"type":"function_call","name":"update_plan","arguments":{"plan":[
            {"step":"Fix webhook signature","status":"completed"},
            {"step":"Run regression tests","status":"completed"}]}}}).to_string() + "\n"));
        body.push_str(&(json!({"timestamp":iso_from_ms(now_ms()),"type":"event_msg","payload":{"type":"task_complete"}}).to_string() + "\n"));
        tmp.write_aged("codex-sessions/2026/12/11/rollout-main.jsonl", body, 5);
        let res = sync_harness_session_into_store(&mut store, &opts);
        assert_eq!(res.at("changed"), &json!(true));
        assert_eq!(parses(&codex_log, KIND_CODEX), 2);
        assert_eq!(parses(&agy_log, KIND_AGY), 1);
        let state = &store.state;
        assert_eq!(state.arr("tracks")[2].s("status"), "done");
        assert_eq!(state.arr("agents")[2].s("status"), "idle");
        let codex_tasks: Vec<&str> = state
            .arr("tasks")
            .iter()
            .filter(|t| t.s("trackId") == "track-auto-codexcodex")
            .map(|t| t.s("status"))
            .collect();
        assert_eq!(codex_tasks, ["done", "done"]);
        assert_eq!(state.arr("tasks").len(), 6);

        // The Antigravity conversation ages out of the window → its agent goes idle, but its
        // plan is not declared finished: one step was still open when it stopped writing.
        let res = sync_harness_session_into_store(
            &mut store,
            &{
                let mut o = opts.clone();
                o.set("nowMs", (now_ms() + 3 * 3_600_000) as f64);
                o
            },
        );
        assert_eq!(res.at("count"), &json!(1), "only the live Claude process is still listed");
        assert_eq!(store.state.arr("tracks")[0].s("status"), "running");
        assert_eq!(store.state.arr("agents")[0].s("status"), "idle");
    }

    #[test]
    fn plan_moves_follow_the_session() {
        let step = |status: &'static str| Step { title: "x".into(), status };
        let statuses = |steps: &[Step]| steps.iter().map(|s| s.status).collect::<Vec<_>>();

        let mut steps = vec![step("running"), step("pending"), step("pending")];
        apply_plan_moves(&mut steps, &json!({"advance": true}));
        assert_eq!(statuses(&steps), ["done", "running", "pending"]);
        apply_plan_moves(&mut steps, &json!({"done": [2], "start": 3}));
        assert_eq!(statuses(&steps), ["done", "done", "running"]);
        apply_plan_moves(&mut steps, &json!({"advance": true}));
        assert_eq!(statuses(&steps), ["done", "done", "done"]);

        let mut fresh = vec![step("pending"), step("pending")];
        apply_plan_moves(&mut fresh, &json!({"advance": true}));
        assert_eq!(statuses(&fresh), ["running", "pending"]);
        apply_plan_moves(&mut fresh, &json!({"start": 9}));
        assert_eq!(statuses(&fresh), ["running", "pending"], "an out-of-range step changes nothing");
    }

    #[test]
    fn open_links_reach_the_right_window() {
        assert_eq!(native_open_url("codex-01a2-ff").as_deref(), Some("codex://threads/01a2-ff"));
        assert_eq!(native_open_url("agy-1234"), None);
        assert_eq!(native_open_url("codex-../../x"), None);
        // A Claude session the desktop app knows opens its own window; any other is imported.
        let home = std::env::temp_dir().join(format!("vp-open-{}", std::process::id()));
        let dir = home.join("Library/Application Support/Claude/claude-code-sessions/acct/space");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("backlog"), "").unwrap();
        fs::write(
            dir.join("local_abc-123.json"),
            r#"{"sessionId":"local_abc-123","cliSessionId":"11111111-2222-3333-4444-555555555555"}"#,
        )
        .unwrap();
        let old = std::env::var_os("HOME");
        std::env::set_var("HOME", &home);
        let known = native_open_url("11111111-2222-3333-4444-555555555555");
        let other = native_open_url("99999999-2222-3333-4444-555555555555");
        match old {
            Some(v) => std::env::set_var("HOME", v),
            None => std::env::remove_var("HOME"),
        }
        let _ = fs::remove_dir_all(&home);
        assert_eq!(known.as_deref(), Some("claude://code/continue?session=local_abc-123"));
        assert_eq!(other.as_deref(), Some("claude://resume?session=99999999-2222-3333-4444-555555555555"));
    }

    #[test]
    fn a_session_another_agent_started_says_who_asked_and_for_what() {
        let bus = "[EdgeDock Bus from @gemini · kind=review] 请直接针对以下协作消息给出精简结论：\n\n检查专利文件\n\n第二段";
        assert_eq!(asked_title(bus, None), "Antigravity 请来：检查专利文件\n\n第二段");
        assert_eq!(asked_title("检查图纸", Some("Codex")), "Codex 请来：检查图纸");
        assert_eq!(asked_title("检查图纸", None), "检查图纸");

        let home = TempDir::new("bg-name");
        let meta = |extra: Value| {
            let mut v = json!({"pid": std::process::id(), "sessionId": "s", "cwd": "/w", "name": "w-4f", "nameSource": "derived"});
            for (k, x) in extra.as_object().unwrap() {
                v.set(k, x.clone());
            }
            home.write("m.json", v.to_string());
            parse_claude_meta(Path::new(&home.path("m.json")), 10).unwrap()
        };
        let run = meta(json!({"entrypoint": "sdk-cli"}));
        assert!(run.background && run.name.is_none());
        let terminal = meta(json!({"entrypoint": "cli"}));
        assert!(!terminal.background && terminal.name.as_deref() == Some("w-4f"));
        assert!(!meta(json!({"entrypoint": "claude-desktop", "hostSessionId": "local_1"})).background);
        assert_eq!(meta(json!({"entrypoint": "sdk-cli", "nameSource": "user"})).name.as_deref(), Some("w-4f"));
        let opened = json!({"entrypoint": "claude-desktop", "hostSessionId": "local_1", "nameSource": "user", "name": "[EdgeDock Bus from @gemini · kind=chat] 请直接"});
        assert!(meta(opened).name.is_none());
    }

    #[test]
    fn the_claude_app_only_takes_a_session_nothing_else_runs() {
        let home = TempDir::new("held");
        let dir = PathBuf::from(home.path("sessions"));
        let held = |record: Value| {
            home.write("sessions/1.json", record.to_string());
            claude_held_in(&dir, "s", &|_| true)
        };
        let pid = std::process::id();
        assert_eq!(held(json!({"pid": pid, "sessionId": "s", "entrypoint": "sdk-cli"})), Some(ClaudeHeld::Background));
        assert_eq!(held(json!({"pid": pid, "sessionId": "s", "entrypoint": "cli"})), Some(ClaudeHeld::Terminal));
        assert_eq!(held(json!({"pid": pid, "sessionId": "s", "entrypoint": "claude-desktop", "hostSessionId": "local_1"})), None);
        assert_eq!(held(json!({"pid": "nope", "sessionId": "s", "entrypoint": "sdk-cli"})), None);
        assert_eq!(held(json!({"pid": pid, "sessionId": "other", "entrypoint": "sdk-cli"})), None);
    }

    #[test]
    fn claude_shows_what_was_said_and_the_last_reply() {
        let lines = [
            json!({"type":"user","uuid":"u1","message":{"role":"user","content":"修一下侧栏"}}),
            json!({"type":"assistant","message":{"id":"a1","role":"assistant","content":[{"type":"text","text":"先看代码"}]}}),
            json!({"type":"assistant","message":{"id":"a2","role":"assistant","content":[{"type":"tool_use","id":"t1","name":"Read","input":{}}]}}),
            json!({"type":"user","uuid":"u2","toolUseResult":{},"message":{"role":"user","content":[
                {"type":"tool_result","tool_use_id":"t1","content":"..."},{"type":"text","text":"Tool loaded."}]}}),
            json!({"type":"assistant","message":{"id":"a3","role":"assistant","content":[{"type":"text","text":"侧栏已修好"}]}}),
        ];
        let raw: String = lines.iter().map(|l| format!("{l}\n")).collect();
        let tail = parse_claude_tail(&raw);
        let texts: Vec<&str> = tail.conclusions.iter().map(|m| m.content.as_str()).collect();
        assert_eq!(texts, ["修一下侧栏", "侧栏已修好"]);
    }

    #[test]
    fn codex_and_antigravity_calls_read_in_plain_words() {
        let codex = |v: Value| describe_codex_call(&v);
        assert_eq!(codex(json!({"type":"custom_tool_call","name":"exec","input":"text(await tools.exec_command({cmd:\"npm test\", workdir:\"/x\"}))"})).unwrap(), "运行：npm test");
        assert_eq!(codex(json!({"type":"function_call","name":"js","arguments":"{\"code\":\"x\",\"title\":\"打开网页\"}"})).unwrap(), "打开网页");
        assert_eq!(codex(json!({"type":"function_call","name":"wait","arguments":"{}"})), None);
        assert_eq!(describe_agy_call("read_file", &json!({"Path":"\"/a/b.ts\""})).unwrap(), "读取 b.ts");
        assert_eq!(describe_agy_call("update_steps", &json!({})), None);
    }

    #[test]
    fn claude_activity_follows_tool_calls() {
        let lines = [
            json!({"type":"user","uuid":"u1","message":{"role":"user","content":"跑一下测试"}}),
            json!({"type":"assistant","timestamp":"t1","message":{"id":"a1","role":"assistant","content":[
                {"type":"tool_use","id":"t1","name":"Bash","input":{"command":"npm test","description":"Run the tests"}}]}}),
            json!({"type":"assistant","message":{"id":"a2","role":"assistant","content":[
                {"type":"tool_use","id":"t2","name":"mcp__ccd_turn__update_plan","input":{}}]}}),
        ];
        let raw: String = lines.iter().map(|l| format!("{l}\n")).collect();
        assert_eq!(parse_claude_tail(&raw).activity.s("text"), "运行：Run the tests");
        let done = raw + &json!({"type":"assistant","message":{"id":"a3","role":"assistant","content":[{"type":"text","text":"测试都过了"}]}}).to_string();
        assert!(parse_claude_tail(&done).activity.is_null());
        assert_eq!(describe_tool_call("Read", &json!({"file_path":"/a/b/App.tsx"})).unwrap(), "读取 App.tsx");
        assert!(asks_for_computer_control("mcp__computer-use__request_access"));
        assert!(asks_for_computer_control("mcp__remote-devices__computer-use__request_full_control"));
        assert!(!asks_for_computer_control("mcp__computer-use__app_click"));
    }

    #[test]
    fn claude_mid_turn_messages_show() {
        let lines = [
            json!({"type":"user","uuid":"u1","message":{"role":"user","content":"开始做"}}),
            json!({"type":"queue-operation","operation":"enqueue","content":"另外查一下"}),
            json!({"type":"attachment","uuid":"q1","timestamp":"2026-12-12T08:08:00Z","attachment":{
                "type":"queued_command","prompt":"另外查一下","source_uuid":"s1","commandMode":"prompt",
                "origin":{"kind":"human"},"humanTurn":true}}),
            json!({"type":"attachment","uuid":"q2","attachment":{"type":"queued_command",
                "prompt":"<task-notification>done</task-notification>","commandMode":"task-notification",
                "origin":{"kind":"task-notification"}}}),
            json!({"type":"attachment","uuid":"q3","attachment":{"type":"queued_command","prompt":"子代理报告",
                "commandMode":"prompt","origin":{"kind":"peer"},"isMeta":true}}),
            json!({"type":"api-request-blob","hash":"h","message":{"role":"user","content":"另外查一下"}}),
            json!({"type":"assistant","message":{"id":"a1","role":"assistant","content":[{"type":"text","text":"查好了"}]}}),
        ];
        let raw: String = lines.iter().map(|l| format!("{l}\n")).collect();
        let tail = parse_claude_tail(&raw);
        let texts: Vec<&str> = tail.conclusions.iter().map(|m| m.content.as_str()).collect();
        assert_eq!(texts, ["开始做", "另外查一下", "查好了"]);
        assert_eq!(tail.conclusions[1].external_id, "claude-u:s1");
        assert_eq!(tail.plan.last_user_prompt, "另外查一下");
    }

    #[test]
    fn codex_shows_final_answers_only() {
        let tmp = TempDir::new("codex-phase");
        let line = |v: Value| v.to_string() + "\n";
        let mut body = line(json!({"type":"session_meta","payload":{"id":"phase-1","cwd":"/tmp/p"}}));
        body += &line(json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"修一下登录"}]}}));
        body += &line(json!({"type":"response_item","payload":{"type":"message","role":"assistant","phase":"commentary","content":[{"type":"output_text","text":"我先看看代码"}]}}));
        body += &line(json!({"type":"response_item","payload":{"type":"message","role":"assistant","phase":"final_answer","content":[{"type":"output_text","text":"登录已修好"}]}}));
        tmp.write_aged("rollout-phase.jsonl", body, 5);
        let path = tmp.path("rollout-phase.jsonl");
        let parsed = parse_codex_file(Path::new(&path), &path).unwrap();
        let texts: Vec<&str> = parsed.messages.iter().map(|m| m.content.as_str()).collect();
        assert_eq!(texts, ["修一下登录", "登录已修好"]);
    }

    #[test]
    fn older_tasks_of_a_session_stop_speaking_for_it() {
        let live = json!({"sessionId":"codex-1","status":"idle"});
        let mut state = json!({
            "tracks": [
                {"id":"old","sessionId":"codex-1","status":"review_ready","updatedAt":"2026-12-12T08:00:00Z","pendingPrompt":{"x":1},
                 "harnessSession":{"sessionId":"codex-1","status":"busy"}},
                {"id":"new","sessionId":"codex-1","status":"done","updatedAt":"2026-12-14T10:48:00Z"},
                {"id":"other","sessionId":"claude-2","status":"running","updatedAt":"2026-12-01T00:00:00Z"}
            ],
            "tasks": [{"id":"t1","trackId":"old","status":"running"},{"id":"t2","trackId":"other","status":"running"}]
        });
        assert!(settle_older_tracks(&mut state, "codex-1", 1, &live));
        let old = &state.arr("tracks")[0];
        assert_eq!(old.s("status"), "done");
        assert_eq!(old.at("harnessSession").s("status"), "idle");
        assert!(old.at("pendingPrompt").is_null());
        assert_eq!(state.arr("tracks")[2].s("status"), "running");
        assert_eq!(state.arr("tasks")[0].s("status"), "pending");
        assert_eq!(state.arr("tasks")[1].s("status"), "running");
        assert!(!settle_older_tracks(&mut state, "codex-1", 1, &live));
    }

    #[test]
    fn base64_round_trip() {
        assert_eq!(decode_base64("aGVsbG8=").unwrap(), b"hello");
        assert_eq!(decode_base64("aGk").unwrap(), b"hi");
    }

    #[test]
    fn claude_next_step_box_until_you_reply() {
        let wrap = r#"{"timestamp":"2026-12-14T08:00:00Z","message":{"role":"assistant","id":"m1","content":[{"type":"tool_use","id":"w1","name":"mcp__ccd_turn__wrap_up","input":{"recap":"改好了","ask":"开始接入吗？","actions":[{"label":"开始接入"},{"action":"commit"}]}}]}}"#;
        let tail = parse_claude_tail(wrap);
        assert_eq!(tail.next_step.s("recap"), "改好了");
        assert_eq!(tail.next_step.at("actions").as_array().map(|a| a.len()), Some(2));
        let replied = format!("{wrap}\n{}", r#"{"timestamp":"2026-12-14T08:01:00Z","message":{"role":"user","content":"开始接入"}}"#);
        assert!(parse_claude_tail(&replied).next_step.is_null());
    }

    #[test]
    fn codex_question_waits_until_you_reply() {
        let tmp = TempDir::new("codex-ask");
        let line = |v: Value| v.to_string() + "\n";
        let args = json!({"questions":[{"title":"用哪个价？","options":["建议零售价","先询价"]}]}).to_string();
        let mut body = line(json!({"type":"session_meta","payload":{"id":"ask-1","cwd":"/tmp/p"}}));
        body += &line(json!({"type":"response_item","payload":{"type":"function_call","name":"request_user_input_async","call_id":"c1","arguments":args}}));
        tmp.write_aged("rollout-ask.jsonl", &body, 5);
        let path = tmp.path("rollout-ask.jsonl");
        let parsed = parse_codex_file(Path::new(&path), &path).unwrap();
        assert_eq!(parsed.question.s("toolUseId"), "c1");
        assert_eq!(parsed.question.at("questions")[0].s("question"), "用哪个价？");
        assert_eq!(parsed.question.at("questions")[0].at("options")[1].s("label"), "先询价");
        body += &line(json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"先询价"}]}}));
        tmp.write_aged("rollout-ask2.jsonl", body, 5);
        let path = tmp.path("rollout-ask2.jsonl");
        assert!(parse_codex_file(Path::new(&path), &path).unwrap().question.is_null());
    }

    #[test]
    fn transcript_listing_shapes() {
        let tmp = TempDir::new("shapes");
        let opts = discovery_fixture(&tmp);
        let agy = list_active_antigravity_sessions(&json!({"brainDir": opts.s("brainDir")}));
        assert_eq!(agy.as_array().unwrap().len(), 1);
        let a = &agy[0];
        let keys: Vec<&String> = a.as_object().unwrap().keys().collect();
        assert_eq!(
            keys,
            ["provider", "sessionId", "rawConversationId", "name", "title", "model", "status", "alive",
             "updatedAtMs", "updatedAt", "jsonlPath", "steps", "messages"]
        );
        assert_eq!(a.s("sessionId"), "agy-conv-main-001");
        assert_eq!(a.s("status"), "busy");
        assert_eq!(a.at("alive"), &json!(true));
        assert_eq!(a.at("steps").to_string(), r#"[{"title":"分析日志结构","status":"done"},{"title":"实现零提示自动发现","status":"running"}]"#);
        assert_eq!(a.arr("messages").len(), 1);
        assert_eq!(a.arr("messages")[0].s("content"), "自动同步任务进度");
        // Older than maxAgeMs → not listed (and not opened).
        assert_eq!(list_active_antigravity_sessions(&json!({"brainDir": opts.s("brainDir"), "maxAgeMs": 1000})), json!([]));
        assert_eq!(list_active_antigravity_sessions(&json!({"brainDir": opts.s("brainDir"), "maxSessions": 0})), json!([]));

        let codex = list_active_codex_sessions(&json!({"codexSessionsDir": opts.s("codexSessionsDir")}));
        assert_eq!(codex.as_array().unwrap().len(), 1);
        let c = &codex[0];
        let keys: Vec<&String> = c.as_object().unwrap().keys().collect();
        assert_eq!(
            keys,
            ["provider", "sessionId", "cwd", "name", "title", "model", "status", "alive",
             "updatedAtMs", "updatedAt", "jsonlPath", "steps", "messages"]
        );
        assert_eq!(c.s("name"), "billing-api");
        assert_eq!(c.s("title"), "修复 webhook 签名");
        assert_eq!(c.s("status"), "busy");
        assert_eq!(c.arr("messages").len(), 2);
        let rollout = c.s("jsonlPath").to_string();
        // Same file through the single-file entry point, with an old mtime → idle and not alive.
        let old = parse_codex_rollout(&rollout, Some((now_ms() - 3_600_000) as f64));
        assert_eq!(old.s("status"), "idle");
        assert_eq!(old.at("alive"), &json!(false));
        assert!(old.at("updatedAtMs").is_i64(), "whole-millisecond values serialise as integers");
        let sub = tmp.path("codex-sessions/2026/12/11/rollout-sub.jsonl");
        assert_eq!(parse_codex_rollout(&sub, None), Value::Null);

        // A Codex session in a temp directory is noise unless asked for.
        tmp.write(
            "codex-sessions/2026/12/11/rollout-tmp.jsonl",
            json!({"type":"session_meta","payload":{"cwd":"/tmp/job-1"}}).to_string() + "\n",
        );
        set_age(Path::new(&tmp.path("codex-sessions/2026/12/11")), 5);
        let codex = list_active_codex_sessions(&json!({"codexSessionsDir": opts.s("codexSessionsDir")}));
        assert_eq!(codex.as_array().unwrap().len(), 1);
        let codex = list_active_codex_sessions(&json!({"codexSessionsDir": opts.s("codexSessionsDir"), "includeEphemeral": true}));
        assert_eq!(codex.as_array().unwrap().len(), 2);
        let tmp_session = codex.as_array().unwrap().iter().find(|s| s.s("cwd") == "/tmp/job-1").unwrap();
        // No id in the meta line → the file name is the id.
        assert_eq!(tmp_session.s("sessionId"), "codex-rollout-tmp");
        assert_eq!(tmp_session.s("title"), "job-1 任务");
    }

    #[cfg(unix)]
    fn fake_claude(tmp: &TempDir, script: &str) -> String {
        use std::os::unix::fs::PermissionsExt;
        let bin = tmp.write(".local/bin/claude", format!("#!/bin/sh\n{script}\n"));
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
        tmp.0.to_string_lossy().into_owned()
    }

    #[test]
    fn claude_question_waits_until_answered() {
        let ask = r#"{"timestamp":"2026-12-14T08:00:00Z","message":{"role":"assistant","id":"m1","content":[{"type":"tool_use","id":"tu1","name":"AskUserQuestion","input":{"questions":[{"question":"用哪种？","header":"方式","multiSelect":false,"options":[{"label":"A (Recommended)","description":"甲"},{"label":"B","description":"乙"}]}]}}]}}"#;
        let tail = parse_claude_tail(ask);
        assert_eq!(tail.question.at("toolUseId").as_str(), Some("tu1"));
        assert_eq!(tail.question.at("questions").as_array().map(|q| q.len()), Some(1));
        let answered = format!("{ask}\n{}", r#"{"message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"tu1","content":"ok"}]},"toolUseResult":{}}"#);
        assert!(parse_claude_tail(&answered).question.is_null());
        let typed = format!("{ask}\n{}", r#"{"message":{"role":"user","content":"不用了"}}"#);
        assert!(parse_claude_tail(&typed).question.is_null());
    }

    #[cfg(unix)]
    #[test]
    fn inbox_matches_only_its_session() {
        let sid = "61cb3245-43af-4d96-a2f5-6e8a6be2ff8d";
        assert!(command_runs_session(&format!("claude --output-format stream-json --session-id={sid} --x"), sid));
        assert!(command_runs_session(&format!("claude --resume {sid}"), sid));
        assert!(!command_runs_session("claude --resume=18d614dd-5ca8-438c-b18d-9d15f93f8fa6", sid));
        assert!(claude_inbox_socket("../etc").is_none());
    }

    #[cfg(unix)]
    #[test]
    fn open_window_found_without_the_session_on_its_command_line() {
        let tmp = TempDir::new("holders");
        let dir = PathBuf::from(tmp.path("sessions"));
        let sock = tmp.write("in.sock", "");
        let me = std::process::id();
        tmp.write("sessions/1.json", &json!({"pid": me, "sessionId": "s1", "messagingSocketPath": sock}).to_string());
        tmp.write("sessions/2.json", &json!({"pid": me, "sessionId": "s2", "messagingSocketPath": "/nope.sock"}).to_string());
        tmp.write("sessions/3.json", &json!({"pid": 999_999_999, "sessionId": "s3", "messagingSocketPath": sock}).to_string());
        assert_eq!(claude_holders(&dir, "s1", &|_| true), vec![Some(PathBuf::from(&sock))]);
        // Open, but its inbox is gone: still open, so no second copy may run.
        assert_eq!(claude_holders(&dir, "s2", &|_| true), vec![None]);
        assert!(claude_holders(&dir, "s3", &|_| true).is_empty(), "a dead process holds nothing");
        assert!(claude_holders(&dir, "s1", &|_| false).is_empty(), "the number now belongs to another program");
        assert!(claude_holders(&dir, "s4", &|_| true).is_empty());
    }

    #[test]
    fn forward_chat_modes() {
        if std::env::var("EDGEDOCK_DISABLE_WAKE").ok().as_deref() == Some("1") {
            return;
        }
        let tmp = TempDir::new("fwd");
        let (sess, proj) = claude_fixture(&tmp);
        let base = json!({"sessionsDir": sess, "projectsDir": proj});
        let with_home = |home: &str, extra: Value| {
            let mut o = base.clone();
            o.set("homeDir", home);
            crate::store::merge_into(&mut o, &extra);
            o
        };

        // No session id → unavailable, before anything else is looked at.
        assert_eq!(forward_chat_to_claude_session(&json!({}), "hi", &base).to_string(), r#"{"mode":"unavailable"}"#);
        assert_eq!(forward_chat_to_claude_session(&Value::Null, "hi", &base).s("mode"), "unavailable");

        // A live, non-idle session is never interrupted.
        let busy = forward_chat_to_claude_session(&json!({"sessionId":"sid-beta-222"}), "hi", &base);
        assert_eq!(
            busy.to_string(),
            r#"{"mode":"busy","reason":"主控会话 sid-beta 正在执行中，消息已转入通信总线防冲突"}"#
        );

        // Idle session + a `claude` on the lookup path → resumed with the trimmed stdout.
        let ok_home = TempDir::new("fwd-ok");
        let home = fake_claude(&ok_home, r#"printf '  reply to [%s] [%s] [%s] [%s] in %s  \n' "$1" "$2" "$3" "$4" "$(pwd)""#);
        let cwd = tmp.mkdir("workdir");
        let res = forward_chat_to_claude_session(
            &json!({"sessionId":"sid-alpha-111","cwd":cwd}),
            "你好 world",
            &with_home(&home, json!({})),
        );
        assert_eq!(
            res.to_string(),
            json!({"mode":"resumed","reply":format!("reply to [--resume] [sid-alpha-111] [-p] [你好 world] in {cwd}")}).to_string()
        );

        // Codex / Antigravity: the message goes to that conversation's own CLI, by its bare id.
        let cli_dir = TempDir::new("fwd-cli");
        let cli = fake_claude(&cli_dir, r#"printf 'got'; for a in "$@"; do printf ' [%s]' "$a"; done"#);
        let cli_bin = format!("{cli}/.local/bin/claude");
        let empty = tmp.mkdir("no-sessions");
        let opts = json!({"codexSessionsDir": empty, "brainDir": empty, "codexBin": cli_bin, "agyBin": cli_bin, "forceWake": true});
        let codex = json!({"provider":"codex","sessionId":"codex-abc-123","cwd":cwd});
        let bin = cli_session_forward_target(&codex, &opts).unwrap().unwrap();
        assert_eq!(
            forward_chat_to_cli_session(&codex, &bin, "再审", &opts).s("reply"),
            "got [exec] [resume] [--skip-git-repo-check] [--] [abc-123] [再审]"
        );
        // A conversation the desktop app holds open refuses a second writer → queued instead.
        let held_dir = TempDir::new("fwd-held");
        let held = fake_claude(
            &held_dir,
            r#"if [ "$1" = exec ]; then echo "thread-store conflict: thread x already has an active writer" >&2; exit 1; fi; printf 'Queued [%s] [%s] [%s] [%s]' "$1" "$2" "$3" "$5""#,
        );
        let held_bin = format!("{held}/.local/bin/claude");
        assert_eq!(forward_chat_to_cli_session(&codex, &held_bin, "再审", &opts).to_string(), r#"{"mode":"queued"}"#);

        let agy = json!({"provider":"antigravity","sessionId":"agy-def-456"});
        let bin = cli_session_forward_target(&agy, &opts).unwrap().unwrap();
        assert_eq!(
            forward_chat_to_cli_session(&agy, &bin, "继续", &opts).s("reply"),
            "got [--conversation] [def-456] [-p] [继续]"
        );
        assert!(cli_session_forward_target(&json!({"provider":"claude","sessionId":"x"}), &opts).is_none());

        // Non-zero exit → failed with stderr (trimmed, capped at 300 UTF-16 units).
        let fail_home = TempDir::new("fwd-fail");
        let home = fake_claude(&fail_home, r#"echo "  boom: $2  " >&2; exit 3"#);
        let res = forward_chat_to_claude_session(&json!({"sessionId":"unknown-session"}), "x", &with_home(&home, json!({})));
        assert_eq!(res.to_string(), r#"{"mode":"failed","error":"boom: unknown-session"}"#);

        // Non-zero exit without stderr → Node's "Command failed: <command line>" message.
        let quiet_home = TempDir::new("fwd-quiet");
        let home = fake_claude(&quiet_home, "exit 1");
        let res = forward_chat_to_claude_session(&json!({"sessionId":"s"}), "x", &with_home(&home, json!({})));
        assert_eq!(res.s("mode"), "failed");
        assert!(res.s("error").starts_with(&format!("Command failed: {home}/.local/bin/claude --resume s -p x --append-system-prompt 若是新功能")));
        assert!(res.s("error").ends_with("过程复述。") && u16_len(res.s("error")) <= 300);

        // A hung child is killed at the timeout.
        let slow_home = TempDir::new("fwd-slow");
        let home = fake_claude(&slow_home, "exec sleep 30");
        let started = Instant::now();
        let res = forward_chat_to_claude_session(&json!({"sessionId":"s"}), "x", &with_home(&home, json!({"timeoutMs": 300})));
        assert_eq!(res.s("mode"), "failed");
        assert!(started.elapsed() < Duration::from_secs(10), "took {:?}", started.elapsed());

        // Output beyond 1 MiB kills the child and fails.
        let loud_home = TempDir::new("fwd-loud");
        let home = fake_claude(&loud_home, "exec yes aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
        let res = forward_chat_to_claude_session(&json!({"sessionId":"s"}), "x", &with_home(&home, json!({})));
        assert_eq!(res.to_string(), r#"{"mode":"failed","error":"stdout maxBuffer length exceeded"}"#);
    }

    /// Manual, read-only comparison helper: `VP_SYNC_DUMP=<out.json> [VP_SYNC_OPTS=<json>]
    /// cargo test session_sync::tests::dump_for_comparison -- --ignored`.
    #[test]
    #[ignore]
    fn dump_for_comparison() {
        let Ok(out) = std::env::var("VP_SYNC_DUMP") else { return };
        let options: Value = std::env::var("VP_SYNC_OPTS")
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_else(|| json!({}));
        let seed: Value = std::env::var("VP_SYNC_STATE")
            .ok()
            .and_then(|p| fs::read_to_string(p).ok())
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_else(|| json!({"milestones":[],"epics":[],"agents":[],"tracks":[],"tasks":[],"masterMessages":[]}));
        let mut store = Store::in_memory(seed);
        let claude = list_active_claude_sessions(&options);
        let agy = list_active_antigravity_sessions(&options);
        let codex = list_active_codex_sessions(&options);
        let started = Instant::now();
        let result = sync_harness_session_into_store(&mut store, &options);
        let first = started.elapsed();
        let started = Instant::now();
        let mut later_changed = 0;
        for _ in 0..20 {
            if sync_harness_session_into_store(&mut store, &options).t("changed") {
                later_changed += 1;
            }
        }
        let later = started.elapsed() / 20;
        eprintln!("first sync {first:?}, cached sync {later:?}, later ticks that changed: {later_changed}");
        let plans: Vec<Value> = claude
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|s| s.opt_s("jsonlPath"))
            .map(|p| json!({"path": p, "plan": extract_plan_from_claude_jsonl(p), "conclusions": extract_conclusion_messages_from_claude_jsonl(p, 12)}))
            .collect();
        let dump = json!({"claude": claude, "agy": agy, "codex": codex, "plans": plans, "result": result, "state": store.state});
        fs::write(out, serde_json::to_string_pretty(&dump).unwrap()).unwrap();
    }
}
