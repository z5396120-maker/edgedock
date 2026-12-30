//! Real local quota/usage collection (port of `server/local-telemetry.mjs`).
//!
//! Sources, all read-only local logs written by other tools:
//! * Codex `~/.codex/sessions/**/*.jsonl`: official `rate_limits` plus per-turn token usage;
//! * Antigravity `~/.gemini/antigravity/brain/*/.system_generated/logs/transcript*.jsonl`:
//!   official `[quota]` notices plus planner token usage (last 2 MiB of each log);
//! * Claude `~/.claude/projects/**/*.jsonl`: measured usage only (no official percentage).
//!
//! Two deliberate differences from the Node version:
//! * every Claude model is folded into ONE quota row (`mergedModels` lists the parts);
//! * parsed per-file results are cached process-wide by path + file stamp, so unchanged logs
//!   are never re-read. Everything that depends on "now" is computed from the cached,
//!   time-independent per-file results on every call.

use crate::store::Store;
use crate::util::{self, num, to_num, truthy, V};
use regex::Regex;
use serde_json::{json, Map, Value};
use std::cmp::Ordering;
use std::collections::HashMap;
use std::ffi::OsString;
use std::fs;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, UNIX_EPOCH};

const ONE_HOUR_MS: f64 = 3_600_000.0;
const FIVE_HOURS_MS: f64 = 18_000_000.0;
const TWENTY_FOUR_HOURS_MS: f64 = 86_400_000.0;
const TEN_MINUTES_MS: f64 = 600_000.0;
const ANTIGRAVITY_TAIL_BYTES: u64 = 2 * 1024 * 1024;

/// Model names the old demo seed shipped with; they are replaced by real ones when seen.
const SEED_PLACEHOLDER_MODELS: [&str; 5] = [
    "Claude Opus 4.6",
    "Claude Sonnet 4.6",
    "Gemini 3 Pro",
    "Claude Haiku 4.5",
    "Gemini 3 Flash",
];

// ---------------------------------------------------------------------------------------------
// JS-flavoured helpers
// ---------------------------------------------------------------------------------------------

/// JS `Math.round` (halves round towards +infinity).
fn js_round(x: f64) -> f64 {
    let f = x.floor();
    if x - f >= 0.5 {
        f + 1.0
    } else {
        f
    }
}

/// JS template-literal formatting of a number.
fn fmt_num(x: f64) -> String {
    if x.is_nan() {
        "NaN".to_string()
    } else if x.is_infinite() {
        if x > 0.0 { "Infinity" } else { "-Infinity" }.to_string()
    } else if x.fract() == 0.0 && x.abs() < 1.0e15 {
        format!("{}", x as i64)
    } else {
        format!("{x}")
    }
}

/// JS `x.toFixed(1)`: exact ties (`.25` / `.75`) round up, where Rust rounds half to even.
fn to_fixed1(x: f64) -> String {
    let quarters = x * 4.0;
    if x.is_finite() && x >= 0.0 && x < 1.0e15 && quarters.fract() == 0.0 && quarters % 2.0 == 1.0 {
        let tenths = (x * 10.0).ceil() as i64;
        return format!("{}.{}", tenths / 10, tenths % 10);
    }
    format!("{x:.1}")
}

/// JS `String.prototype.trim` (also strips U+FEFF, does not strip U+0085).
fn js_trim(s: &str) -> &str {
    s.trim_matches(|c: char| (c.is_whitespace() && c != '\u{85}') || c == '\u{feff}')
}

/// JS `String(value)`.
fn js_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => fmt_num(n.as_f64().unwrap_or(f64::NAN)),
        Value::Array(items) => items
            .iter()
            .map(|item| if item.is_null() { String::new() } else { js_string(item) })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".to_string(),
    }
}

/// JS `Number(value || 0)`.
fn num_or0(v: &Value) -> f64 {
    if truthy(v) {
        to_num(v)
    } else {
        0.0
    }
}

/// JS `Date.parse(value || '') || fallback`.
fn parse_ts(v: &Value, fallback: f64) -> f64 {
    match v.as_str().and_then(util::parse_iso_ms) {
        Some(ms) if ms != 0 => ms as f64,
        _ => fallback,
    }
}

/// `JSON.parse` of one log line. `JSON.parse` accepts lone `\uD8xx` surrogate escapes (they show
/// up when another tool truncated a string in the middle of an emoji); serde_json does not, so
/// those are rewritten to U+FFFD and the line is parsed again instead of being dropped.
fn parse_json_line(line: &str) -> Option<Value> {
    match serde_json::from_str::<Value>(line) {
        Ok(v) => Some(v),
        Err(_) if line.contains("\\u") => {
            let fixed = fix_lone_surrogates(line)?;
            serde_json::from_str::<Value>(&fixed).ok()
        }
        Err(_) => None,
    }
}

fn fix_lone_surrogates(line: &str) -> Option<String> {
    let b = line.as_bytes();
    let hex4 = |at: usize| -> Option<u32> {
        let chunk = b.get(at..at + 4)?;
        if !chunk.iter().all(u8::is_ascii_hexdigit) {
            return None;
        }
        u32::from_str_radix(std::str::from_utf8(chunk).ok()?, 16).ok()
    };
    let mut out: Vec<u8> = Vec::with_capacity(b.len());
    let mut changed = false;
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'\\' || i + 1 >= b.len() {
            out.push(b[i]);
            i += 1;
            continue;
        }
        if b[i + 1] == b'u' {
            if let Some(code) = hex4(i + 2) {
                if (0xD800..0xDC00).contains(&code) {
                    let paired = b.get(i + 6) == Some(&b'\\')
                        && b.get(i + 7) == Some(&b'u')
                        && matches!(hex4(i + 8), Some(low) if (0xDC00..0xE000).contains(&low));
                    if paired {
                        out.extend_from_slice(&b[i..i + 12]);
                        i += 12;
                    } else {
                        out.extend_from_slice(b"\\ufffd");
                        changed = true;
                        i += 6;
                    }
                } else if (0xDC00..0xE000).contains(&code) {
                    out.extend_from_slice(b"\\ufffd");
                    changed = true;
                    i += 6;
                } else {
                    out.extend_from_slice(&b[i..i + 6]);
                    i += 6;
                }
                continue;
            }
        }
        out.push(b[i]);
        out.push(b[i + 1]);
        i += 2;
    }
    if !changed {
        return None;
    }
    String::from_utf8(out).ok()
}

fn add_to_hourly_buckets(buckets: &mut [f64; 6], ts: f64, now_ms: f64, tokens: f64) {
    let age_ms = now_ms - ts;
    if age_ms < -60_000.0 || age_ms > ONE_HOUR_MS || age_ms.is_nan() {
        return;
    }
    let clamped = age_ms.max(0.0);
    let idx = 5 - (clamped / TEN_MINUTES_MS).floor().clamp(0.0, 5.0) as usize;
    buckets[idx] += js_round(tokens / 1000.0);
}

fn format_duration_ms(diff_ms: f64) -> String {
    let mins_left = js_round(diff_ms / 60_000.0).max(0.0);
    if mins_left.is_nan() {
        return "NaNm".to_string();
    }
    if mins_left == 0.0 {
        return crate::util::tr("已重置", "reset").to_string();
    }
    let mins_left = mins_left.min(9.0e15) as i64;
    let days = mins_left / 1440;
    let hours = (mins_left % 1440) / 60;
    let mins = mins_left % 60;
    if days > 0 {
        return if hours > 0 { format!("{days}d{hours}h") } else { format!("{days}d") };
    }
    if hours > 0 {
        return if mins > 0 { format!("{hours}h{mins}m") } else { format!("{hours}h") };
    }
    format!("{mins}m")
}

fn format_reset_countdown(resets_at_sec: &Value, now_ms: f64) -> String {
    if !truthy(resets_at_sec) || !to_num(resets_at_sec).is_finite() {
        return crate::util::tr("5h 滚动窗口", "5h rolling window").to_string();
    }
    let diff_ms = to_num(resets_at_sec) * 1000.0 - now_ms;
    if diff_ms <= 0.0 {
        return crate::util::tr("已重置", "reset").to_string();
    }
    crate::trf!("{}后重置", "resets in {}", format_duration_ms(diff_ms))
}

fn format_tokens_compact(tokens: f64) -> String {
    let n = if tokens.is_nan() { 0.0 } else { tokens };
    if n >= 1_000_000.0 {
        return format!("{}M", to_fixed1(n / 1_000_000.0));
    }
    format!("{}K", fmt_num(js_round(n / 1000.0)))
}

/// `Math.max(0, Math.min(100, Math.round(100 - Number(used))))`.
fn remaining_from_used(used: &Value) -> f64 {
    let rem = js_round(100.0 - to_num(used));
    if rem.is_nan() {
        rem
    } else {
        rem.clamp(0.0, 100.0)
    }
}

// ---------------------------------------------------------------------------------------------
// File listing and the per-file cache
// ---------------------------------------------------------------------------------------------

/// Identity of one version of a file. Any write changes at least one of these.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Stamp {
    mtime_secs: i64,
    mtime_nanos: u32,
    size: u64,
    /// inode, ctime seconds, ctime nanoseconds (zeros where unavailable).
    extra: (u64, i64, i64),
}

#[derive(Clone, Debug)]
struct FileInfo {
    path: PathBuf,
    /// Node's `stat.mtimeMs` (fractional milliseconds).
    mtime_ms: f64,
    stamp: Stamp,
}

fn file_info(path: PathBuf, meta: &fs::Metadata) -> Option<FileInfo> {
    let modified = meta.modified().ok()?;
    let (secs, nanos) = match modified.duration_since(UNIX_EPOCH) {
        Ok(d) => (d.as_secs() as i64, d.subsec_nanos()),
        Err(e) => {
            let d = e.duration();
            if d.subsec_nanos() == 0 {
                (-(d.as_secs() as i64), 0)
            } else {
                (-(d.as_secs() as i64) - 1, 1_000_000_000 - d.subsec_nanos())
            }
        }
    };
    #[cfg(unix)]
    let extra = {
        use std::os::unix::fs::MetadataExt;
        (meta.ino(), meta.ctime(), meta.ctime_nsec())
    };
    #[cfg(not(unix))]
    let extra = (0u64, 0i64, 0i64);
    Some(FileInfo {
        path,
        mtime_ms: secs as f64 * 1000.0 + nanos as f64 / 1.0e6,
        stamp: Stamp { mtime_secs: secs, mtime_nanos: nanos, size: meta.len(), extra },
    })
}

/// Directory entries in byte order of their names, which is what Node's `readdirSync` returns
/// (libuv sorts with `alphasort`); the order decides ties between files with equal mtimes.
fn read_dir_sorted(dir: &Path) -> Option<Vec<(OsString, fs::FileType)>> {
    let mut entries: Vec<(OsString, fs::FileType)> = fs::read_dir(dir)
        .ok()?
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let file_type = entry.file_type().ok()?;
            Some((entry.file_name(), file_type))
        })
        .collect();
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    Some(entries)
}

fn walk_jsonl(dir: &Path, collected: &mut Vec<FileInfo>) {
    let Some(entries) = read_dir_sorted(dir) else { return };
    for (name, file_type) in entries {
        let full_path = dir.join(&name);
        if file_type.is_dir() {
            walk_jsonl(&full_path, collected);
        } else if file_type.is_file() && name.to_string_lossy().ends_with(".jsonl") {
            if let Ok(meta) = fs::metadata(&full_path) {
                if let Some(info) = file_info(full_path, &meta) {
                    collected.push(info);
                }
            }
        }
    }
}

fn sort_newest_first(files: &mut [FileInfo]) {
    files.sort_by(|a, b| b.mtime_ms.partial_cmp(&a.mtime_ms).unwrap_or(Ordering::Equal));
}

fn list_recent_jsonl_files(root: Option<&Path>, max_files: usize, now_ms: f64) -> Vec<FileInfo> {
    let Some(root) = root else { return Vec::new() };
    if !root.exists() {
        return Vec::new();
    }
    let mut collected = Vec::new();
    walk_jsonl(root, &mut collected);
    if collected.is_empty() {
        return collected;
    }
    sort_newest_first(&mut collected);
    let recent_24h =
        collected.iter().filter(|f| now_ms - f.mtime_ms <= TWENTY_FOUR_HOURS_MS).count();
    if recent_24h >= collected.len().min(4) {
        // `collected` is sorted newest first, so the recent files are exactly its prefix.
        collected.retain(|f| now_ms - f.mtime_ms <= TWENTY_FOUR_HOURS_MS);
        collected.truncate(max_files);
    } else {
        let keep = max_files.min(collected.len()).max(4);
        collected.truncate(keep);
    }
    collected
}

type FileCache<T> = Mutex<HashMap<PathBuf, (Stamp, Arc<T>)>>;

fn lock<T>(cache: &FileCache<T>) -> MutexGuard<'_, HashMap<PathBuf, (Stamp, Arc<T>)>> {
    cache.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn claude_cache() -> &'static FileCache<ClaudeFile> {
    static CACHE: OnceLock<FileCache<ClaudeFile>> = OnceLock::new();
    CACHE.get_or_init(Default::default)
}

fn codex_cache() -> &'static FileCache<CodexFile> {
    static CACHE: OnceLock<FileCache<CodexFile>> = OnceLock::new();
    CACHE.get_or_init(Default::default)
}

fn antigravity_cache() -> &'static FileCache<AntigravityFile> {
    static CACHE: OnceLock<FileCache<AntigravityFile>> = OnceLock::new();
    CACHE.get_or_init(Default::default)
}

/// The parsed form of `file`, reused while its stamp is unchanged. The stamp was taken (by the
/// directory listing) before the file is read, so a write that races with the read can only
/// make the next call parse again, never leave stale data behind. Unreadable files yield an
/// empty result that is not cached. The lock is not held while parsing.
fn cached<T: Default>(
    cache: &FileCache<T>,
    file: &FileInfo,
    parse: impl FnOnce(&FileInfo) -> Option<T>,
) -> Arc<T> {
    if let Some((stamp, parsed)) = lock(cache).get(&file.path) {
        if *stamp == file.stamp {
            return Arc::clone(parsed);
        }
    }
    match parse(file) {
        Some(parsed) => {
            let parsed = Arc::new(parsed);
            lock(cache).insert(file.path.clone(), (file.stamp, Arc::clone(&parsed)));
            parsed
        }
        None => {
            lock(cache).remove(&file.path);
            Arc::new(T::default())
        }
    }
}

/// Drops entries for files that vanished or fell out of the scanned set under `root`.
/// Entries under other roots (tests with their own directories) only go when the file is gone.
fn evict<T>(cache: &FileCache<T>, root: &Path, used: &[FileInfo]) {
    lock(cache).retain(|path, _| {
        if path.starts_with(root) {
            used.iter().any(|f| &f.path == path)
        } else {
            path.exists()
        }
    });
}

/// Streams a file line by line (`raw.split('\n')` without loading the whole file).
/// Returns `false` when the file could not be read completely.
fn for_each_line(path: &Path, mut f: impl FnMut(usize, &str)) -> bool {
    let Ok(file) = fs::File::open(path) else { return false };
    let mut reader = BufReader::with_capacity(256 * 1024, file);
    let mut buf: Vec<u8> = Vec::new();
    let mut idx = 0usize;
    loop {
        buf.clear();
        match reader.read_until(b'\n', &mut buf) {
            Ok(0) => break,
            Ok(_) => {}
            Err(_) => return false,
        }
        if buf.last() == Some(&b'\n') {
            buf.pop();
        }
        f(idx, &String::from_utf8_lossy(&buf));
        idx += 1;
        if buf.capacity() > 8 * 1024 * 1024 {
            buf = Vec::new();
        }
    }
    true
}

/// Last `max_bytes` of a file. `Some(empty)` for an empty or non-regular file.
fn read_tail(path: &Path, max_bytes: u64) -> Option<Vec<u8>> {
    let mut file = fs::File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() == 0 {
        return Some(Vec::new());
    }
    let size = meta.len().min(max_bytes);
    file.seek(SeekFrom::Start(meta.len() - size)).ok()?;
    let mut buf = Vec::with_capacity(size as usize);
    file.take(size).read_to_end(&mut buf).ok()?;
    Some(buf)
}

fn intern(models: &mut Vec<String>, model: &str) -> u32 {
    match models.iter().position(|m| m == model) {
        Some(i) => i as u32,
        None => {
            models.push(model.to_string());
            (models.len() - 1) as u32
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Per-model accumulators
// ---------------------------------------------------------------------------------------------

struct Rec {
    model: String,
    last_seen_ms: f64,
    usage_last_hour_tokens: f64,
    usage_last_hour_calls: f64,
    hourly_buckets: [f64; 6],
    tokens_5h: f64,
    quota_pct: Option<f64>,
    quota_resets_at_ms: f64,
    quota_seen_ms: f64,
}

/// Insertion-ordered map of model -> accumulator (a JS `Map`).
#[derive(Default)]
struct Recs {
    list: Vec<Rec>,
    index: HashMap<String, usize>,
}

impl Recs {
    fn ensure(&mut self, model: &str) -> &mut Rec {
        let idx = match self.index.get(model) {
            Some(&i) => i,
            None => {
                self.list.push(Rec {
                    model: model.to_string(),
                    last_seen_ms: 0.0,
                    usage_last_hour_tokens: 0.0,
                    usage_last_hour_calls: 0.0,
                    hourly_buckets: [0.0; 6],
                    tokens_5h: 0.0,
                    quota_pct: None,
                    quota_resets_at_ms: 0.0,
                    quota_seen_ms: 0.0,
                });
                self.index.insert(model.to_string(), self.list.len() - 1);
                self.list.len() - 1
            }
        };
        &mut self.list[idx]
    }
}

impl Rec {
    fn add_usage(&mut self, ts: f64, now_ms: f64, display_tokens: f64, tokens_5h: f64) {
        if now_ms - ts <= ONE_HOUR_MS && ts <= now_ms + 60_000.0 {
            self.usage_last_hour_tokens += display_tokens;
            self.usage_last_hour_calls += 1.0;
            add_to_hourly_buckets(&mut self.hourly_buckets, ts, now_ms, display_tokens);
        }
        if now_ms - ts <= FIVE_HOURS_MS && ts <= now_ms + 60_000.0 {
            self.tokens_5h += tokens_5h;
        }
    }
}

fn by_recency(a: &Rec, b: &Rec) -> Ordering {
    b.last_seen_ms
        .partial_cmp(&a.last_seen_ms)
        .unwrap_or(Ordering::Equal)
        .then_with(|| {
            b.usage_last_hour_tokens
                .partial_cmp(&a.usage_last_hour_tokens)
                .unwrap_or(Ordering::Equal)
        })
}

fn buckets_value(buckets: &[f64; 6]) -> Value {
    Value::Array(buckets.iter().map(|b| num(*b)).collect())
}

/// One quota row with the key order the Node version produced.
#[allow(clippy::too_many_arguments)]
/// One limit window ("5h" or "7d") in the same shape for every vendor, so the board can show
/// them side by side. `resetsAtMs` is null when the vendor did not say.
fn quota_window(label: &str, remaining_pct: f64, resets_at_ms: Option<f64>) -> Value {
    json!({
        "label": label,
        "remainingPct": remaining_pct,
        "resetsAtMs": resets_at_ms.filter(|ms| ms.is_finite() && *ms > 0.0),
    })
}

fn quota_row(
    model: &str,
    provider: &str,
    quota_kind: &str,
    remaining_pct: Value,
    remaining_label: String,
    reset_label: String,
    usage_tokens: f64,
    usage_calls: f64,
    buckets: &[f64; 6],
    source: &str,
) -> Value {
    let mut row = Map::new();
    row.insert("model".into(), Value::from(model));
    row.insert("provider".into(), Value::from(provider));
    row.insert("quotaKind".into(), Value::from(quota_kind));
    row.insert("remainingPct".into(), remaining_pct);
    row.insert("remainingLabel".into(), Value::from(remaining_label));
    row.insert("resetLabel".into(), Value::from(reset_label));
    row.insert("usageLastHourTokens".into(), num(usage_tokens));
    row.insert("usageLastHourCalls".into(), num(usage_calls));
    row.insert("hourlyBuckets".into(), buckets_value(buckets));
    row.insert("source".into(), Value::from(source));
    Value::Object(row)
}

// ---------------------------------------------------------------------------------------------
// Codex
// ---------------------------------------------------------------------------------------------

/// The four fields of an official `rate_limits` snapshot the board reads.
#[derive(Clone)]
struct RateLimits {
    primary_used: Value,
    primary_resets_at: Value,
    secondary_used: Value,
    secondary_resets_at: Value,
}

enum CodexEvent {
    /// `turn_context`: the model becomes current.
    Turn { model: u32, ts: f64 },
    /// `token_count` carrying official limits; `model` is the current model, if any.
    Rate { ts: f64, limits: RateLimits, model: Option<u32> },
    /// `token_count` with a new usage snapshot.
    Usage { model: u32, ts: f64, tokens: f64 },
}

#[derive(Default)]
struct CodexFile {
    models: Vec<String>,
    events: Vec<CodexEvent>,
}

fn parse_codex_file(file: &FileInfo) -> Option<CodexFile> {
    let mut out = CodexFile::default();
    let mut current_model: Option<u32> = None;
    let mut prev_total_tokens = -1.0f64;

    let ok = for_each_line(&file.path, |_, line| {
        let trimmed = js_trim(line);
        if trimmed.is_empty() {
            return;
        }
        // Only these two entry kinds are read; skip the JSON parse for everything else.
        if !trimmed.contains("turn_context") && !trimmed.contains("token_count") {
            return;
        }
        let Some(entry) = parse_json_line(trimmed) else { return };
        let payload = entry.at("payload");

        if entry.s("type") == "turn_context" && payload.t("model") {
            let model = intern(&mut out.models, &js_string(payload.at("model")));
            current_model = Some(model);
            let ts = parse_ts(entry.at("timestamp"), file.mtime_ms);
            out.events.push(CodexEvent::Turn { model, ts });
            return;
        }

        if entry.s("type") == "event_msg" && payload.s("type") == "token_count" {
            let ts = parse_ts(entry.at("timestamp"), file.mtime_ms);
            // An empty model name is falsy in JS: it never counts as the "current" model.
            let active_model = current_model.filter(|m| !out.models[*m as usize].is_empty());
            let rate_limits = payload.at("rate_limits");
            if rate_limits.t("primary") {
                let primary = rate_limits.at("primary");
                let secondary = rate_limits.at("secondary");
                out.events.push(CodexEvent::Rate {
                    ts,
                    limits: RateLimits {
                        primary_used: primary.at("used_percent").clone(),
                        primary_resets_at: primary.at("resets_at").clone(),
                        secondary_used: secondary.at("used_percent").clone(),
                        secondary_resets_at: secondary.at("resets_at").clone(),
                    },
                    model: active_model,
                });
            }

            let info = payload.at("info");
            if let Some(total_snap) =
                info.at("total_token_usage").at("total_tokens").as_f64()
            {
                if total_snap <= prev_total_tokens {
                    return;
                }
                prev_total_tokens = total_snap;
            }

            let last = info.at("last_token_usage");
            if let (true, Some(model)) = (truthy(last), active_model) {
                let tokens = num_or0(last.at("input_tokens")) + num_or0(last.at("output_tokens"));
                out.events.push(CodexEvent::Usage { model, ts, tokens });
            }
        }
    });
    ok.then_some(out)
}

struct CodexTelemetry {
    quotas: Vec<Value>,
    primary_model: Option<String>,
}

fn parse_codex_telemetry(codex_dir: Option<&Path>, now_ms: f64) -> CodexTelemetry {
    let files = list_recent_jsonl_files(codex_dir, 16, now_ms);
    if let Some(root) = codex_dir {
        evict(codex_cache(), root, &files);
    }
    if files.is_empty() {
        return CodexTelemetry { quotas: Vec::new(), primary_model: None };
    }

    let mut recs = Recs::default();
    let mut latest_limits: Option<RateLimits> = None;
    let mut latest_rate_ts = -1.0f64;
    let mut latest_rate_model: Option<String> = None;

    for file in &files {
        let parsed = cached(codex_cache(), file, parse_codex_file);
        for event in &parsed.events {
            match event {
                CodexEvent::Turn { model, ts } => {
                    let rec = recs.ensure(&parsed.models[*model as usize]);
                    rec.last_seen_ms = rec.last_seen_ms.max(*ts);
                }
                CodexEvent::Rate { ts, limits, model } => {
                    if *ts >= latest_rate_ts {
                        latest_limits = Some(limits.clone());
                        latest_rate_ts = *ts;
                        if let Some(model) = model {
                            latest_rate_model = Some(parsed.models[*model as usize].clone());
                        }
                    }
                }
                CodexEvent::Usage { model, ts, tokens } => {
                    let rec = recs.ensure(&parsed.models[*model as usize]);
                    rec.last_seen_ms = rec.last_seen_ms.max(*ts);
                    rec.add_usage(*ts, now_ms, *tokens, *tokens);
                }
            }
        }
    }

    if let Some(model) = &latest_rate_model {
        recs.ensure(model);
    }

    let mut sorted = recs.list;
    sorted.sort_by(by_recency);
    let recent_count =
        sorted.iter().filter(|m| now_ms - m.last_seen_ms <= TWENTY_FOUR_HOURS_MS).count();
    let models: Vec<&Rec> = if recent_count > 0 {
        sorted.iter().filter(|m| now_ms - m.last_seen_ms <= TWENTY_FOUR_HOURS_MS).collect()
    } else {
        sorted.iter().take(1).collect()
    };

    let expired = |resets_at: &Value| -> bool {
        let resets_at_ms = num_or0(resets_at) * 1000.0;
        resets_at_ms != 0.0 && !resets_at_ms.is_nan() && resets_at_ms <= now_ms
    };
    let official = latest_limits.as_ref().filter(|l| !l.primary_used.is_null());
    let primary_expired =
        latest_limits.as_ref().map(|l| expired(&l.primary_resets_at)).unwrap_or(false);
    let primary_rem: Option<f64> = official
        .map(|l| if primary_expired { 100.0 } else { remaining_from_used(&l.primary_used) });
    let secondary_rem: Option<f64> =
        latest_limits.as_ref().filter(|l| !l.secondary_used.is_null()).map(|l| {
            if expired(&l.secondary_resets_at) {
                100.0
            } else {
                remaining_from_used(&l.secondary_used)
            }
        });

    let quotas = models
        .iter()
        .map(|m| match (official, primary_rem) {
            (Some(limits), Some(primary_rem)) => {
                let remaining_label = match secondary_rem {
                    Some(secondary_rem) => crate::trf!(
                        "5h 余 {}% · 7d 余 {}%",
                        "5h {}% left · 7d {}% left",
                        fmt_num(primary_rem),
                        fmt_num(secondary_rem)
                    ),
                    None => crate::trf!("5h 余 {}%", "5h {}% left", fmt_num(primary_rem)),
                };
                let reset_label = if primary_expired {
                    crate::util::tr("5h 已重置", "5h reset").to_string()
                } else {
                    format_reset_countdown(&limits.primary_resets_at, now_ms)
                };
                let mut row = quota_row(
                    &m.model,
                    crate::util::tr("OpenAI Codex (实返)", "OpenAI Codex (live)"),
                    "provider",
                    num(primary_rem),
                    remaining_label,
                    reset_label,
                    m.usage_last_hour_tokens,
                    m.usage_last_hour_calls,
                    &m.hourly_buckets,
                    "codex-live",
                );
                // Codex writes its limits after every reply: that moment is the reading's age.
                row.set("observedAtMs", num(latest_rate_ts));
                let reset_ms = |v: &Value, gone: bool| (!gone).then(|| num_or0(v) * 1000.0);
                let mut windows = vec![quota_window(
                    "5h",
                    primary_rem,
                    reset_ms(&limits.primary_resets_at, primary_expired),
                )];
                if let Some(secondary_rem) = secondary_rem {
                    windows.push(quota_window(
                        "7d",
                        secondary_rem,
                        reset_ms(&limits.secondary_resets_at, expired(&limits.secondary_resets_at)),
                    ));
                }
                row.set("windows", Value::Array(windows));
                row
            }
            _ => quota_row(
                &m.model,
                crate::util::tr("OpenAI Codex (仅实测用量)", "OpenAI Codex (measured usage only)"),
                "usage_only",
                Value::Null,
                format!("5h {} tok", format_tokens_compact(m.tokens_5h)),
                crate::util::tr("未返回剩余%", "no % reported").to_string(),
                m.usage_last_hour_tokens,
                m.usage_last_hour_calls,
                &m.hourly_buckets,
                "codex-live",
            ),
        })
        .collect();

    CodexTelemetry {
        quotas,
        primary_model: models.first().map(|m| m.model.clone()).filter(|m| !m.is_empty()),
    }
}

// ---------------------------------------------------------------------------------------------
// Antigravity
// ---------------------------------------------------------------------------------------------

enum AntigravityEvent {
    Quota { model: u32, ts: f64, pct: f64, resets_at_ms: f64 },
    Planner { model: u32, ts: f64, display_tokens: f64, weighted_tokens: f64, cache_read: f64 },
}

#[derive(Default)]
struct AntigravityFile {
    models: Vec<String>,
    events: Vec<AntigravityEvent>,
}

fn quota_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)\[quota\]\s+model\s+([^\s]+)\s+is low on quota\s*\(([0-9]+)%\s+remaining(?:,\s+resets at\s+([^)\s]+))?\)",
        )
        .expect("static regex")
    })
}

fn parse_antigravity_file(file: &FileInfo) -> Option<AntigravityFile> {
    let bytes = read_tail(&file.path, ANTIGRAVITY_TAIL_BYTES)?;
    let text = String::from_utf8_lossy(&bytes);
    let mut out = AntigravityFile::default();

    for line in text.split('\n') {
        let trimmed = js_trim(line);
        if trimmed.is_empty() {
            continue;
        }
        // Only these two entry kinds are read; skip the JSON parse for everything else.
        if !trimmed.contains("SYSTEM_MESSAGE") && !trimmed.contains("PLANNER_RESPONSE") {
            continue;
        }
        let Some(entry) = parse_json_line(trimmed) else { continue };
        let ts = parse_ts(entry.at("created_at"), file.mtime_ms);
        let entry_type = entry.s("type");

        if entry_type == "SYSTEM_MESSAGE" {
            if let Some(content) = entry.at("content").as_str().filter(|c| c.contains("[quota]")) {
                if let Some(caps) = quota_regex().captures(content) {
                    let model_name = js_trim(caps.get(1).map(|m| m.as_str()).unwrap_or(""));
                    let pct = caps
                        .get(2)
                        .and_then(|m| m.as_str().parse::<f64>().ok())
                        .unwrap_or(f64::NAN)
                        .clamp(0.0, 100.0);
                    let resets_at_ms = caps
                        .get(3)
                        .and_then(|m| util::parse_iso_ms(m.as_str()))
                        .map(|ms| ms as f64)
                        .unwrap_or(0.0);
                    let model = intern(&mut out.models, model_name);
                    out.events.push(AntigravityEvent::Quota { model, ts, pct, resets_at_ms });
                }
                continue;
            }
        }

        if entry_type == "PLANNER_RESPONSE" {
            let Some(model_name) = entry.at("model").as_str().map(js_trim).filter(|m| !m.is_empty())
            else {
                continue;
            };
            let input_tok = num_or0(entry.at("input_tokens"));
            let output_tok = num_or0(entry.at("output_tokens"));
            let cache_read = num_or0(entry.at("cache_read_tokens"));
            let display_tokens = input_tok + output_tok;
            let weighted_tokens = display_tokens + js_round(cache_read * 0.1);
            let model = intern(&mut out.models, model_name);
            out.events.push(AntigravityEvent::Planner {
                model,
                ts,
                display_tokens,
                weighted_tokens,
                cache_read,
            });
        }
    }
    Some(out)
}

struct AntigravityTelemetry {
    quotas: Vec<Value>,
    primary_model: Option<String>,
}

fn parse_antigravity_telemetry(brain_dir: &Path, now_ms: f64) -> AntigravityTelemetry {
    let empty = || AntigravityTelemetry { quotas: Vec::new(), primary_model: None };
    if !brain_dir.exists() {
        evict(antigravity_cache(), brain_dir, &[]);
        return empty();
    }
    let Some(entries) = read_dir_sorted(brain_dir) else { return empty() };

    let mut log_files: Vec<FileInfo> = Vec::new();
    for (name, file_type) in entries {
        if !file_type.is_dir() {
            continue;
        }
        let logs_root = brain_dir.join(&name).join(".system_generated").join("logs");
        let full_log = logs_root.join("transcript_full.jsonl");
        let compact_log = logs_root.join("transcript.jsonl");
        let target = if full_log.exists() {
            full_log
        } else if compact_log.exists() {
            compact_log
        } else {
            continue;
        };
        let Ok(meta) = fs::metadata(&target) else { continue };
        if let Some(info) = file_info(target, &meta) {
            if now_ms - info.mtime_ms <= TWENTY_FOUR_HOURS_MS {
                log_files.push(info);
            }
        }
    }
    sort_newest_first(&mut log_files);
    log_files.truncate(10);
    evict(antigravity_cache(), brain_dir, &log_files);

    let mut recs = Recs::default();
    for file in &log_files {
        let parsed = cached(antigravity_cache(), file, parse_antigravity_file);
        for event in &parsed.events {
            match event {
                AntigravityEvent::Quota { model, ts, pct, resets_at_ms } => {
                    let rec = recs.ensure(&parsed.models[*model as usize]);
                    rec.last_seen_ms = rec.last_seen_ms.max(*ts);
                    if *ts >= rec.quota_seen_ms {
                        rec.quota_seen_ms = *ts;
                        rec.quota_pct = Some(*pct);
                        rec.quota_resets_at_ms = *resets_at_ms;
                    }
                }
                AntigravityEvent::Planner { model, ts, display_tokens, weighted_tokens, cache_read } => {
                    let rec = recs.ensure(&parsed.models[*model as usize]);
                    rec.last_seen_ms = rec.last_seen_ms.max(*ts);
                    if *display_tokens > 0.0 || *cache_read > 0.0 {
                        rec.add_usage(*ts, now_ms, *display_tokens, *weighted_tokens);
                    }
                }
            }
        }
    }

    let mut sorted = recs.list;
    sorted.sort_by(|a, b| {
        b.quota_pct
            .is_some()
            .cmp(&a.quota_pct.is_some())
            .then_with(|| b.last_seen_ms.partial_cmp(&a.last_seen_ms).unwrap_or(Ordering::Equal))
    });

    let quotas = sorted
        .iter()
        .take(3)
        .map(|m| {
            let live_pct = m
                .quota_pct
                .filter(|_| m.quota_resets_at_ms == 0.0 || m.quota_resets_at_ms > now_ms);
            match live_pct {
                Some(pct) => {
                    let reset_label = if m.quota_resets_at_ms != 0.0 {
                        crate::trf!("{}后重置", "resets in {}", format_duration_ms(m.quota_resets_at_ms - now_ms))
                    } else {
                        crate::util::tr("官方实返", "official").to_string()
                    };
                    quota_row(
                        &m.model,
                        crate::util::tr("Google Antigravity (实返)", "Google Antigravity (live)"),
                        "provider",
                        num(pct),
                        crate::trf!("官方余 {}% · {}", "{}% left (official) · {}", fmt_num(pct), reset_label),
                        reset_label,
                        m.usage_last_hour_tokens,
                        m.usage_last_hour_calls,
                        &m.hourly_buckets,
                        "antigravity-live",
                    )
                }
                None => quota_row(
                    &m.model,
                    crate::util::tr("Google Antigravity (实测用量)", "Google Antigravity (measured usage)"),
                    "usage_only",
                    Value::Null,
                    format!("5h {} tok", format_tokens_compact(m.tokens_5h)),
                    crate::util::tr("未触发低额告警", "no low-quota warning").to_string(),
                    m.usage_last_hour_tokens,
                    m.usage_last_hour_calls,
                    &m.hourly_buckets,
                    "antigravity-live",
                ),
            }
        })
        .collect();

    AntigravityTelemetry {
        quotas,
        primary_model: sorted.first().map(|m| m.model.clone()).filter(|m| !m.is_empty()),
    }
}

// ---------------------------------------------------------------------------------------------
// Antigravity: the CLI's own `agy usage --json`, run every five minutes and on demand
// ---------------------------------------------------------------------------------------------

/// One window of the Antigravity account, as the CLI reported it.
#[derive(Clone, Debug, PartialEq)]
struct AgyWindow {
    id: String,
    remaining_pct: f64,
    resets_at_ms: f64,
}

#[derive(Clone, Debug, Default)]
struct AgyUsage {
    /// When the CLI answered.
    at_ms: f64,
    windows: Vec<AgyWindow>,
}

fn agy_usage_cell() -> &'static Mutex<(Option<AgyUsage>, f64)> {
    static CELL: OnceLock<Mutex<(Option<AgyUsage>, f64)>> = OnceLock::new();
    CELL.get_or_init(|| Mutex::new((None, 0.0)))
}

fn agy_bin() -> Option<PathBuf> {
    let local = util::home_dir().join(".local").join("bin").join("agy");
    if local.is_file() {
        return Some(local);
    }
    std::env::var_os("PATH")?
        .to_str()?
        .split(':')
        .map(|dir| Path::new(dir).join("agy"))
        .find(|p| p.is_file())
}

/// Reads `agy usage --json`. Disabled windows, unknown ids and windows already past their
/// reset are left out; nothing is inferred.
fn parse_agy_usage(v: &Value, now_ms: f64) -> Option<AgyUsage> {
    if v.at("status").as_str() != Some("SUCCESS") || v.at("command").at("name").as_str() != Some("usage") {
        return None;
    }
    let mut windows = Vec::new();
    for group in v.at("command").at("data").arr("groups") {
        if group.at("disabled").as_bool() == Some(true) {
            continue;
        }
        for b in group.arr("buckets") {
            if b.at("disabled").as_bool() == Some(true) {
                continue;
            }
            let id = b.s("id");
            if !matches!(id, "gemini-5h" | "gemini-weekly" | "3p-5h" | "3p-weekly") {
                continue;
            }
            let Some(fraction) = b.at("remaining_fraction").as_f64().filter(|f| (0.0..=1.0).contains(f)) else {
                continue;
            };
            let Some(resets_at_ms) = b.opt_s("reset_time").and_then(util::parse_iso_ms).map(|ms| ms as f64) else {
                continue;
            };
            if resets_at_ms <= now_ms {
                continue;
            }
            windows.push(AgyWindow { id: id.to_string(), remaining_pct: js_round(fraction * 100.0), resets_at_ms });
        }
    }
    (!windows.is_empty()).then(|| AgyUsage { at_ms: now_ms, windows })
}

/// Runs the CLI once, unless it ran less than `min_gap_ms` ago. Blocks up to 30 s; call it
/// off the request thread.
pub fn refresh_agy_usage(min_gap_ms: f64) {
    let now = util::now_ms() as f64;
    {
        let mut cell = agy_usage_cell().lock().unwrap_or_else(|p| p.into_inner());
        if now - cell.1 < min_gap_ms {
            return;
        }
        cell.1 = now;
    }
    let Some(bin) = agy_bin() else { return };
    let Ok(mut child) = crate::agent_launch::command(bin)
        .args(["usage", "--json"])
        .current_dir("/")
        .env("CI", "1")
        .env("AGY_CLI_DISABLE_AUTO_UPDATE", "true")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .spawn()
    else {
        return;
    };
    let mut stdout = child.stdout.take();
    let reader = std::thread::spawn(move || {
        let mut out = String::new();
        if let Some(pipe) = stdout.as_mut() {
            let _ = pipe.take(4 * 1024 * 1024).read_to_string(&mut out);
        }
        out
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let finished = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.success(),
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(100))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break false;
            }
        }
    };
    let out = reader.join().unwrap_or_default();
    if !finished {
        return;
    }
    let parsed = serde_json::from_str::<Value>(out.trim())
        .ok()
        .and_then(|v| parse_agy_usage(&v, util::now_ms() as f64));
    if let Some(usage) = parsed {
        agy_usage_cell().lock().unwrap_or_else(|p| p.into_inner()).0 = Some(usage);
    }
}

/// The CLI's latest answer as quota rows: one for Gemini models, one for the Claude/GPT
/// models Antigravity also offers. Windows that have reset since are dropped.
fn agy_usage_rows(usage: &AgyUsage, now_ms: f64) -> Vec<Value> {
    let live = |id: &str| usage.windows.iter().find(|w| w.id == id && w.resets_at_ms > now_ms);
    let mut rows = Vec::new();
    for (prefix, model) in [("gemini", crate::util::tr("Gemini 模型", "Gemini models")), ("3p", crate::util::tr("Claude / GPT 模型", "Claude / GPT models"))] {
        let five = live(&format!("{prefix}-5h"));
        let week = live(&format!("{prefix}-weekly"));
        let Some(main) = five.or(week) else { continue };
        let mut parts = Vec::new();
        if let Some(w) = five {
            parts.push(crate::trf!("5h 余 {}%", "5h {}% left", fmt_num(w.remaining_pct)));
        }
        if let Some(w) = week {
            parts.push(crate::trf!("7d 余 {}%", "7d {}% left", fmt_num(w.remaining_pct)));
        }
        let mut row = quota_row(
            model,
            crate::util::tr("Google Antigravity (官方 usage)", "Google Antigravity (official usage)"),
            "provider",
            num(main.remaining_pct),
            parts.join(" · "),
            crate::trf!("{}后重置", "resets in {}", format_duration_ms(main.resets_at_ms - now_ms)),
            0.0,
            0.0,
            &[0.0; 6],
            "antigravity-live",
        );
        row.set("observedAtMs", num(usage.at_ms));
        let windows: Vec<Value> = [("5h", five), ("7d", week)]
            .into_iter()
            .filter_map(|(label, w)| w.map(|w| quota_window(label, w.remaining_pct, Some(w.resets_at_ms))))
            .collect();
        row.set("windows", Value::Array(windows));
        rows.push(row);
    }
    rows
}

// ---------------------------------------------------------------------------------------------
// Claude
// ---------------------------------------------------------------------------------------------

enum ClaudeKey {
    /// `message.id` (streamed messages are logged several times under one id).
    Id(String),
    /// No id: the line number within its file.
    Line(usize),
}

struct ClaudeItem {
    key: ClaudeKey,
    model: u32,
    ts: f64,
    output_tokens: f64,
    display_tokens: f64,
    weighted_tokens: f64,
}

#[derive(Default)]
struct ClaudeFile {
    models: Vec<String>,
    /// Usage entries in first-appearance order, already de-duplicated by message id.
    items: Vec<ClaudeItem>,
}

/// The JS replacement rule for two log entries of one message.
fn claude_item_wins(output_tokens: f64, ts: f64, prev_output_tokens: f64, prev_ts: f64) -> bool {
    output_tokens > prev_output_tokens || (output_tokens == prev_output_tokens && ts > prev_ts)
}

fn parse_claude_file(file: &FileInfo) -> Option<ClaudeFile> {
    let mut models: Vec<String> = Vec::new();
    let mut items: Vec<ClaudeItem> = Vec::new();
    // First item of each message id, for de-duplicating while reading.
    let mut by_id: HashMap<String, usize> = HashMap::new();
    // The winner rule is an order-independent "first maximum" only while every value compares;
    // a NaN (malformed token count) switches this file to keeping every entry as-is.
    let mut reducible = true;

    let ok = for_each_line(&file.path, |idx, line| {
        let trimmed = js_trim(line);
        if trimmed.is_empty() {
            return;
        }
        // An entry is only used when `message.model` and `message.usage` exist; skip the JSON
        // parse (most of the cost on multi-megabyte tool-result lines) when it cannot have them.
        if !trimmed.contains("\"usage\"") || !trimmed.contains("\"model\"") {
            return;
        }
        let Some(entry) = parse_json_line(trimmed) else { return };
        let msg = entry.at("message");
        if !msg.t("model") || !msg.t("usage") {
            return;
        }
        let model_raw = js_string(msg.at("model"));
        let model = js_trim(&model_raw);
        if model.is_empty() || model.starts_with('<') {
            return;
        }

        let usage = msg.at("usage");
        let output_tokens = num_or0(usage.at("output_tokens"));
        let input_tokens = num_or0(usage.at("input_tokens"));
        let cache_create = num_or0(usage.at("cache_creation_input_tokens"));
        let cache_read = num_or0(usage.at("cache_read_input_tokens"));
        let display_tokens = input_tokens + cache_create + output_tokens;
        let weighted_tokens = display_tokens + js_round(cache_read * 0.1);
        let ts = parse_ts(entry.at("timestamp"), file.mtime_ms);
        let model = intern(&mut models, model);
        let item = |key| ClaudeItem { key, model, ts, output_tokens, display_tokens, weighted_tokens };

        if !msg.t("id") {
            items.push(item(ClaudeKey::Line(idx)));
            return;
        }
        let id = js_string(msg.at("id"));
        if output_tokens.is_nan() {
            reducible = false;
        }
        if !reducible {
            items.push(item(ClaudeKey::Id(id)));
            return;
        }
        match by_id.get(&id) {
            Some(&at) => {
                let prev = &items[at];
                if claude_item_wins(output_tokens, ts, prev.output_tokens, prev.ts) {
                    items[at] = item(ClaudeKey::Id(id));
                }
            }
            None => {
                by_id.insert(id.clone(), items.len());
                items.push(item(ClaudeKey::Id(id)));
            }
        }
    });
    ok.then_some(ClaudeFile { models, items })
}

struct ClaudeTelemetry {
    /// Zero or one row: every Claude model merged.
    quotas: Vec<Value>,
    /// Model names, most recently seen first (the Node order).
    models: Vec<String>,
}

/// Where `edgedock statusline` stores the official Claude rate limits.
pub fn claude_rate_limits_path() -> PathBuf {
    match std::env::var("EDGEDOCK_RATE_LIMITS_FILE") {
        Ok(path) if !path.is_empty() => PathBuf::from(path),
        _ => util::home_dir().join(".edgedock").join("claude-rate-limits.json"),
    }
}

struct ClaudeRateLimits {
    captured_at_ms: f64,
    five_hour_rem: f64,
    five_hour_resets_at: f64,
    seven_day_rem: Option<f64>,
    seven_day_resets_at: Option<f64>,
}

/// Remaining percentage of one window, or `None` once the window has reset (the stored
/// figure is then stale) or the entry is missing.
fn live_window(window: &Value, now_ms: f64) -> Option<(f64, f64)> {
    let used = window.opt_n("used_percentage")?;
    let resets_at = window.opt_n("resets_at")?;
    (used.is_finite() && resets_at * 1000.0 > now_ms)
        .then(|| (js_round(100.0 - used).clamp(0.0, 100.0), resets_at))
}

fn read_claude_rate_limits(path: &Path, now_ms: f64) -> Option<ClaudeRateLimits> {
    let raw = fs::read_to_string(path).ok()?;
    let limits: Value = serde_json::from_str(&raw).ok()?;
    let (five_hour_rem, five_hour_resets_at) = live_window(limits.at("five_hour"), now_ms)?;
    Some(ClaudeRateLimits {
        captured_at_ms: limits.opt_n("capturedAtMs").unwrap_or(0.0),
        five_hour_rem,
        five_hour_resets_at,
        seven_day_rem: live_window(limits.at("seven_day"), now_ms).map(|(rem, _)| rem),
        seven_day_resets_at: live_window(limits.at("seven_day"), now_ms).map(|(_, at)| at),
    })
}

/// `edgedock statusline`: Claude Code pipes its status JSON here after every reply. The
/// official `rate_limits` are saved for the board and echoed as the status line text.
/// Turns Anthropic's usage answer (`utilization` 0–100, ISO `resets_at`) into the shape the
/// statusline stores (`used_percentage`, `resets_at` in epoch seconds).
fn oauth_window(window: &Value) -> Option<Value> {
    let used = window.opt_n("utilization")?;
    let resets_ms = window.opt_s("resets_at").and_then(util::parse_iso_ms)?;
    Some(serde_json::json!({ "used_percentage": used, "resets_at": resets_ms as f64 / 1000.0 }))
}

/// Ask Anthropic for the official Claude limits with the login Claude Code keeps in the
/// macOS keychain (as CodexBar does), and store them where the statusline would. Never
/// refreshes the login itself: an expired token is left for Claude Code to renew.
pub fn refresh_claude_usage(min_gap_ms: f64) {
    static LAST: OnceLock<Mutex<f64>> = OnceLock::new();
    let now = util::now_ms() as f64;
    {
        let mut last = LAST.get_or_init(|| Mutex::new(0.0)).lock().unwrap_or_else(|p| p.into_inner());
        if now - *last < min_gap_ms {
            return;
        }
        *last = now;
    }
    if std::env::var("EDGEDOCK_CLAUDE_USAGE").ok().as_deref() == Some("0") {
        return;
    }
    let Ok(out) = std::process::Command::new("/usr/bin/security")
        .args(["find-generic-password", "-s", "Claude Code-credentials", "-w"])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
    else {
        return;
    };
    let creds: Value = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
    let oauth = creds.at("claudeAiOauth");
    let Some(token) = oauth.opt_s("accessToken").filter(|t| !t.is_empty()) else { return };
    if oauth.opt_n("expiresAt").is_some_and(|exp| exp <= now) {
        return;
    }
    let Ok(resp) = ureq::get("https://api.anthropic.com/api/oauth/usage")
        .set("Authorization", &format!("Bearer {token}"))
        .set("anthropic-beta", "oauth-2025-04-20")
        .set("User-Agent", "edgedock")
        .timeout(Duration::from_secs(15))
        .call()
    else {
        return;
    };
    let Ok(body) = resp.into_json::<Value>() else { return };
    let Some(five_hour) = oauth_window(body.at("five_hour")) else { return };
    let mut saved = Map::new();
    saved.insert("capturedAtMs".into(), Value::from(util::now_ms()));
    saved.insert("source".into(), Value::from("oauth"));
    saved.insert("five_hour".into(), five_hour);
    saved.insert("seven_day".into(), oauth_window(body.at("seven_day")).unwrap_or(Value::Null));
    let path = claude_rate_limits_path();
    if let Some(dir) = path.parent() {
        let _ = fs::create_dir_all(dir);
    }
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    if fs::write(&tmp, Value::Object(saved).to_string()).is_ok() {
        let _ = fs::rename(&tmp, &path);
    }
}

pub fn run_statusline() -> i32 {
    use std::io::Read;
    let mut raw = String::new();
    let _ = std::io::stdin().read_to_string(&mut raw);
    let input: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
    let limits = input.at("rate_limits");
    if !limits.is_object() {
        return 0;
    }
    let path = claude_rate_limits_path();
    let mut saved = Map::new();
    saved.insert("capturedAtMs".into(), Value::from(util::now_ms()));
    saved.insert("five_hour".into(), limits.at("five_hour").clone());
    saved.insert("seven_day".into(), limits.at("seven_day").clone());
    if let Some(dir) = path.parent() {
        let _ = fs::create_dir_all(dir);
    }
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    if fs::write(&tmp, Value::Object(saved).to_string()).is_ok() {
        let _ = fs::rename(&tmp, &path);
    }
    let now_ms = util::now_ms() as f64;
    let mut parts = Vec::new();
    if let Some((rem, _)) = live_window(limits.at("five_hour"), now_ms) {
        parts.push(crate::trf!("5h 余 {}%", "5h {}% left", fmt_num(rem)));
    }
    if let Some((rem, _)) = live_window(limits.at("seven_day"), now_ms) {
        parts.push(crate::trf!("7d 余 {}%", "7d {}% left", fmt_num(rem)));
    }
    if !parts.is_empty() {
        println!("{}", parts.join(" · "));
    }
    0
}

fn parse_claude_telemetry(claude_dir: Option<&Path>, limits_file: Option<&Path>, now_ms: f64) -> ClaudeTelemetry {
    // Scan up to 48 recent JSONL files so active multi-window & subagent logs in the 5h window
    // are not dropped.
    let files = list_recent_jsonl_files(claude_dir, 48, now_ms);
    if let Some(root) = claude_dir {
        evict(claude_cache(), root, &files);
    }
    if files.is_empty() {
        return ClaudeTelemetry { quotas: Vec::new(), models: Vec::new() };
    }

    let parsed: Vec<Arc<ClaudeFile>> =
        files.iter().map(|file| cached(claude_cache(), file, parse_claude_file)).collect();

    // Cross-file de-duplication, keeping first-appearance order of the keys.
    struct Winner<'a> {
        model: &'a str,
        ts: f64,
        output_tokens: f64,
        display_tokens: f64,
        weighted_tokens: f64,
    }
    let mut winners: Vec<Winner> = Vec::new();
    let mut by_key: HashMap<std::borrow::Cow<str>, usize> = HashMap::new();
    for (file, parsed) in files.iter().zip(&parsed) {
        for item in &parsed.items {
            let key: std::borrow::Cow<str> = match &item.key {
                ClaudeKey::Id(id) => std::borrow::Cow::Borrowed(id.as_str()),
                ClaudeKey::Line(idx) => {
                    std::borrow::Cow::Owned(format!("{}:{}", file.path.display(), idx))
                }
            };
            let candidate = Winner {
                model: &parsed.models[item.model as usize],
                ts: item.ts,
                output_tokens: item.output_tokens,
                display_tokens: item.display_tokens,
                weighted_tokens: item.weighted_tokens,
            };
            match by_key.get(&key) {
                Some(&at) => {
                    let prev = &winners[at];
                    if claude_item_wins(item.output_tokens, item.ts, prev.output_tokens, prev.ts) {
                        winners[at] = candidate;
                    }
                }
                None => {
                    by_key.insert(key, winners.len());
                    winners.push(candidate);
                }
            }
        }
    }

    let mut recs = Recs::default();
    for item in &winners {
        let rec = recs.ensure(item.model);
        rec.last_seen_ms = rec.last_seen_ms.max(item.ts);
        rec.add_usage(item.ts, now_ms, item.display_tokens, item.weighted_tokens);
    }

    let mut sorted = recs.list;
    sorted.sort_by(by_recency);
    let is_recent = |m: &&Rec| now_ms - m.last_seen_ms <= TWENTY_FOUR_HOURS_MS;
    let active_recent: Vec<&Rec> = sorted
        .iter()
        .filter(is_recent)
        .filter(|m| m.tokens_5h > 0.0 || m.usage_last_hour_tokens > 0.0)
        .collect();
    let models: Vec<&Rec> = if !active_recent.is_empty() {
        active_recent
    } else if sorted.iter().any(|m| is_recent(&m)) {
        sorted.iter().filter(is_recent).collect()
    } else {
        sorted.iter().take(1).collect()
    };
    if models.is_empty() {
        return ClaudeTelemetry { quotas: Vec::new(), models: Vec::new() };
    }

    // One row for Claude: sums across models, named after the model with the most 5h tokens.
    let mut by_usage: Vec<&Rec> = models.clone();
    by_usage.sort_by(|a, b| b.tokens_5h.partial_cmp(&a.tokens_5h).unwrap_or(Ordering::Equal));
    let mut usage_tokens = 0.0;
    let mut usage_calls = 0.0;
    let mut tokens_5h = 0.0;
    let mut buckets = [0.0f64; 6];
    for m in &models {
        usage_tokens += m.usage_last_hour_tokens;
        usage_calls += m.usage_last_hour_calls;
        tokens_5h += m.tokens_5h;
        for (sum, bucket) in buckets.iter_mut().zip(&m.hourly_buckets) {
            *sum += bucket;
        }
    }
    let mut row = quota_row(
        &by_usage[0].model,
        crate::util::tr("Anthropic (实测用量 · 无官方%)", "Anthropic (measured usage · no official %)"),
        "usage_only",
        Value::Null,
        crate::trf!("5h 已用 {}", "5h used {}", format_tokens_compact(tokens_5h)),
        crate::util::tr("Anthropic 本地未下发%", "Anthropic sent no % locally").to_string(),
        usage_tokens,
        usage_calls,
        &buckets,
        "claude-live",
    );
    let merged_models: Vec<Value> = by_usage
        .iter()
        .map(|m| {
            let mut part = Map::new();
            part.insert("model".into(), Value::from(m.model.as_str()));
            part.insert("tokens5h".into(), num(m.tokens_5h));
            Value::Object(part)
        })
        .collect();
    row.set("mergedModels", Value::Array(merged_models));
    if let Some(limits) = limits_file.and_then(|path| read_claude_rate_limits(path, now_ms)) {
        let reset_label = format_reset_countdown(&num(limits.five_hour_resets_at), now_ms);
        row.set("provider", Value::from(crate::util::tr("Anthropic (实返)", "Anthropic (live)")));
        row.set("quotaKind", Value::from("provider"));
        row.set("remainingPct", num(limits.five_hour_rem));
        if limits.captured_at_ms > 0.0 {
            row.set("observedAtMs", num(limits.captured_at_ms));
        }
        row.set(
            "remainingLabel",
            Value::from(match limits.seven_day_rem {
                Some(week) => crate::trf!("5h 余 {}% · 7d 余 {}%", "5h {}% left · 7d {}% left", fmt_num(limits.five_hour_rem), fmt_num(week)),
                None => crate::trf!("5h 余 {}%", "5h {}% left", fmt_num(limits.five_hour_rem)),
            }),
        );
        row.set("resetLabel", Value::from(reset_label));
        let mut windows = vec![quota_window("5h", limits.five_hour_rem, Some(limits.five_hour_resets_at * 1000.0))];
        if let Some(week) = limits.seven_day_rem {
            windows.push(quota_window("7d", week, limits.seven_day_resets_at.map(|s| s * 1000.0)));
        }
        row.set("windows", Value::Array(windows));
    }

    ClaudeTelemetry { quotas: vec![row], models: models.iter().map(|m| m.model.clone()).collect() }
}

// ---------------------------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------------------------

/// A directory option: absent -> `default`; a non-empty string -> that path; anything else
/// (null, empty) -> disabled, as in the Node version.
fn dir_option(options: &Value, key: &str, default: impl FnOnce() -> Option<PathBuf>) -> Option<PathBuf> {
    match options.get(key) {
        None => default(),
        Some(Value::String(s)) if !s.is_empty() => Some(PathBuf::from(s)),
        Some(_) => None,
    }
}

/// Collects the quota rows of every provider.
///
/// `options` keys (all optional): `claudeDir`, `codexDir`, `brainDir` (log roots) and `nowMs`.
/// When `claudeDir` or `codexDir` is given without `brainDir`, Antigravity is skipped.
///
/// Returns `{ quotas, primaryCodexModel, primaryGeminiModel, claudeModels }`.
pub fn collect_local_telemetry(options: &Value) -> Value {
    let home = util::home_dir();
    let custom_paths_passed =
        (options.t("claudeDir") || options.t("codexDir")) && !options.t("brainDir");
    let claude_dir = dir_option(options, "claudeDir", || Some(home.join(".claude").join("projects")));
    let codex_dir = dir_option(options, "codexDir", || Some(home.join(".codex").join("sessions")));
    let brain_dir = dir_option(options, "brainDir", || {
        (!custom_paths_passed).then(|| home.join(".gemini").join("antigravity").join("brain"))
    });
    let now_ms = match options.get("nowMs") {
        Some(v) if v.is_number() => to_num(v),
        _ => util::now_ms() as f64,
    };

    let codex = parse_codex_telemetry(codex_dir.as_deref(), now_ms);
    let mut antigravity = match &brain_dir {
        Some(dir) => parse_antigravity_telemetry(dir, now_ms),
        None => AntigravityTelemetry { quotas: Vec::new(), primary_model: None },
    };
    // The official usage command beats figures pieced together from conversation logs.
    if !custom_paths_passed && !options.t("brainDir") {
        let usage = agy_usage_cell().lock().unwrap_or_else(|p| p.into_inner()).0.clone();
        if let Some(rows) = usage.map(|u| agy_usage_rows(&u, now_ms)).filter(|r| !r.is_empty()) {
            antigravity.quotas = rows;
        }
    }
    // Official Claude percentages come from the status line capture (`edgedock statusline`).
    // Only read from the real home unless a test names the file explicitly.
    let limits_file = dir_option(options, "claudeRateLimitsFile", || {
        (!options.t("claudeDir")).then(claude_rate_limits_path)
    });
    let claude = parse_claude_telemetry(claude_dir.as_deref(), limits_file.as_deref(), now_ms);

    // Interleave 1 primary model per active provider first so the default 3-row footer shows
    // Codex + Gemini + Claude cleanly.
    let mut quotas: Vec<Value> = [&codex.quotas, &antigravity.quotas, &claude.quotas]
        .iter()
        .filter_map(|rows| rows.first().cloned())
        .collect();
    let seen: Vec<String> = quotas.iter().map(|q| q.s("model").to_string()).collect();
    for rows in [&codex.quotas, &antigravity.quotas, &claude.quotas] {
        for row in rows.iter().skip(1) {
            if !seen.iter().any(|model| model == row.s("model")) {
                quotas.push(row.clone());
            }
        }
    }

    json!({
        "quotas": quotas,
        "primaryCodexModel": codex.primary_model,
        "primaryGeminiModel": antigravity.primary_model,
        "claudeModels": claude.models,
    })
}

fn sync_snapshot(state: &Value) -> String {
    let agent_models: Vec<Value> = state
        .arr("agents")
        .iter()
        .map(|a| json!([a.at("id"), a.at("model")]))
        .collect();
    let llm_models = state.at("llmConfig").at("models");
    json!({
        "modelQuotas": state.at("modelQuotas"),
        "agentModels": agent_models,
        "llmModels": if truthy(llm_models) { llm_models.clone() } else { Value::Null },
    })
    .to_string()
}

/// JS `a || b || 0` over JSON values.
fn first_truthy(a: &Value, b: &Value) -> Value {
    if truthy(a) {
        a.clone()
    } else if truthy(b) {
        b.clone()
    } else {
        Value::from(0)
    }
}

fn set_or_del(target: &mut Value, key: &str, value: &Option<String>) {
    match value {
        Some(v) => target.set(key, v.as_str()),
        None => target.del(key),
    }
}

/// Writes an already collected telemetry result (the value `collect_local_telemetry` returns)
/// into the store. Split from the collection so a caller can collect without holding the store
/// lock and only lock for this cheap step.
pub fn apply_local_telemetry(store: &mut Store, telemetry: &Value) -> Value {
    let quotas = telemetry.arr("quotas");
    if quotas.is_empty() {
        let mut out = json!({ "synced": false, "changed": false });
        if let Some(existing) = store.state.get("modelQuotas") {
            out.set("modelQuotas", existing.clone());
        }
        return out;
    }
    let primary_codex_model: Option<String> =
        telemetry.opt_s("primaryCodexModel").map(str::to_string);
    // Real Claude model names come from the merged row (largest 5h usage first).
    let mut claude_models: Vec<String> = quotas
        .iter()
        .find(|q| q.s("source") == "claude-live")
        .map(|q| {
            q.arr("mergedModels")
                .iter()
                .filter_map(|m| m.opt_s("model").map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    if claude_models.is_empty() {
        claude_models = telemetry
            .arr("claudeModels")
            .iter()
            .filter_map(|m| m.as_str().filter(|s| !s.is_empty()).map(str::to_string))
            .collect();
    }

    let state = &mut store.state;
    let before_snapshot = sync_snapshot(state);

    // Official percentages captured from provider response headers win over local rows.
    let mut header_by_model: Vec<(Value, Value)> = Vec::new();
    for q in state.arr("modelQuotas") {
        if q.s("source") == "provider-header" && q.s("quotaKind") == "provider" {
            let key = q.at("model").clone();
            match header_by_model.iter_mut().find(|(k, _)| *k == key) {
                Some(slot) => slot.1 = q.clone(),
                None => header_by_model.push((key, q.clone())),
            }
        }
    }
    let mut merged_quotas: Vec<Value> = Vec::with_capacity(quotas.len() + header_by_model.len());
    for q in quotas {
        let Some(at) = header_by_model.iter().position(|(k, _)| k == q.at("model")) else {
            merged_quotas.push(q.clone());
            continue;
        };
        let (_, hq) = header_by_model.remove(at);
        let mut merged = q.clone();
        crate::store::merge_into(&mut merged, &hq);
        merged.set(
            "usageLastHourTokens",
            first_truthy(q.at("usageLastHourTokens"), hq.at("usageLastHourTokens")),
        );
        merged.set(
            "usageLastHourCalls",
            first_truthy(q.at("usageLastHourCalls"), hq.at("usageLastHourCalls")),
        );
        if q.arr("hourlyBuckets").iter().any(|n| to_num(n) > 0.0) {
            merged.set("hourlyBuckets", q.at("hourlyBuckets").clone());
        } else {
            match hq.get("hourlyBuckets") {
                Some(buckets) => merged.set("hourlyBuckets", buckets.clone()),
                None => merged.del("hourlyBuckets"),
            }
        }
        merged_quotas.push(merged);
    }
    merged_quotas.extend(header_by_model.into_iter().map(|(_, hq)| hq));
    state.set("modelQuotas", Value::Array(merged_quotas));

    let flagship: Option<String> = claude_models
        .iter()
        .find(|m| {
            let lower = m.to_ascii_lowercase();
            lower.contains("opus") || lower.contains("fable")
        })
        .or(claude_models.first())
        .cloned()
        .or_else(|| primary_codex_model.clone());
    let exec_model: Option<String> =
        primary_codex_model.clone().or_else(|| claude_models.first().cloned());
    let secondary_model: Option<String> = claude_models
        .iter()
        .find(|m| Some(*m) != flagship.as_ref())
        .or(claude_models.first())
        .cloned()
        .or_else(|| primary_codex_model.clone());

    if let Some(agents) = state.get_mut("agents").and_then(Value::as_array_mut) {
        for agent in agents {
            let is_placeholder = agent
                .at("model")
                .as_str()
                .is_some_and(|m| SEED_PLACEHOLDER_MODELS.contains(&m));
            if !is_placeholder {
                continue;
            }
            let id = agent.s("id").to_string();
            if agent.s("role") == "master" {
                set_or_del(agent, "model", &flagship);
            } else if id == "agent-nova"
                || (agent.s("departmentId") == "dept-exec"
                    && agent.s("tier") == "balanced"
                    && id != "agent-pixel")
            {
                set_or_del(agent, "model", &exec_model);
            } else if id == "agent-pixel" || id == "agent-mint" {
                set_or_del(agent, "model", &secondary_model);
            } else if id == "agent-spark" {
                set_or_del(agent, "model", &exec_model);
            }
        }
    }

    if let Some(models) = state
        .get_mut("llmConfig")
        .and_then(|c| c.get_mut("models"))
        .filter(|m| truthy(m))
    {
        for (key, pick) in
            [("flagship", &flagship), ("balanced", &exec_model), ("fast", &secondary_model)]
        {
            match models.at(key).as_str() {
                // Old seed placeholder: replaced like the Node version did.
                Some(current) if SEED_PLACEHOLDER_MODELS.contains(&current) => {
                    set_or_del(models, key, pick)
                }
                // New seed: an empty string means "not chosen yet"; fill it once a real model
                // is known and otherwise leave it empty.
                Some("") => {
                    if let Some(pick) = pick {
                        models.set(key, pick.as_str());
                    }
                }
                _ => {}
            }
        }
    }

    let changed = before_snapshot != sync_snapshot(state);
    let model_quotas = state.at("modelQuotas").clone();
    if changed {
        store.broadcast_state();
    }
    json!({ "synced": true, "changed": changed, "modelQuotas": model_quotas })
}

/// Collects local telemetry and writes `state.modelQuotas` (and placeholder model names).
/// Broadcasts only when the stored quota data actually changed.
///
/// `options`: see [`collect_local_telemetry`]. Returns `{ synced, changed, modelQuotas }`.
pub fn sync_local_telemetry_into_store(store: &mut Store, options: &Value) -> Value {
    let telemetry = collect_local_telemetry(options);
    apply_local_telemetry(store, &telemetry)
}

// ---------------------------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    #[test]
    fn agy_usage_reads_only_live_reported_windows() {
        let now = 1_797_200_000_000.0;
        let iso = |ms: f64| util::iso_from_ms(ms as i64);
        let v = json!({"status":"SUCCESS","command":{"name":"usage","data":{"groups":[
            {"buckets":[
                {"id":"gemini-weekly","remaining_fraction":0.99,"reset_time":iso(now + 86_400_000.0)},
                {"id":"gemini-5h","remaining_fraction":0.97,"reset_time":iso(now + 3_600_000.0)}]},
            {"buckets":[
                {"id":"3p-weekly","remaining_fraction":0,"reset_time":iso(now - 1000.0)},
                {"id":"3p-5h","remaining_fraction":1,"reset_time":null,"disabled":true},
                {"id":"mystery","remaining_fraction":0.5,"reset_time":iso(now + 1000.0)}]}]}}});
        let usage = parse_agy_usage(&v, now).unwrap();
        let ids: Vec<&str> = usage.windows.iter().map(|w| w.id.as_str()).collect();
        assert_eq!(ids, ["gemini-weekly", "gemini-5h"], "reset, disabled and unknown windows are left out");
        let rows = agy_usage_rows(&usage, now);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].s("remainingLabel"), "5h 余 97% · 7d 余 99%");
        assert_eq!(rows[0].at("observedAtMs"), &num(now));
        assert!(agy_usage_rows(&usage, now + 2.0 * 86_400_000.0).is_empty(), "nothing once every window has reset");
        assert!(parse_agy_usage(&json!({"status":"ERROR"}), now).is_none());
    }

    use super::*;
    use crate::util::iso_from_ms;
    use std::time::Duration;

    /// A fixture directory under the system temp dir, removed on drop.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> TempDir {
            let dir = std::env::temp_dir().join(util::uid(&format!("edgedock-telemetry-{tag}")));
            fs::create_dir_all(&dir).expect("create temp dir");
            // Cache keys are the paths the listing produces, so use the canonical form.
            TempDir(dir.canonicalize().expect("canonical temp dir"))
        }
        fn dir(&self, rel: &str) -> PathBuf {
            let dir = self.0.join(rel);
            fs::create_dir_all(&dir).expect("create fixture dir");
            dir
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn write_lines(path: &Path, lines: &[Value]) {
        let body: Vec<String> = lines.iter().map(Value::to_string).collect();
        fs::write(path, body.join("\n") + "\n").expect("write fixture");
    }

    fn set_mtime(path: &Path, ms: i64) {
        let file = fs::File::options().write(true).open(path).expect("open fixture");
        file.set_modified(UNIX_EPOCH + Duration::from_millis(ms as u64)).expect("set mtime");
    }

    fn opts(claude: &Path, codex: &Path, brain: Option<&Path>, now_ms: i64) -> Value {
        let mut o = json!({
            "claudeDir": claude.to_string_lossy(),
            "codexDir": codex.to_string_lossy(),
            "nowMs": now_ms,
        });
        if let Some(brain) = brain {
            o.set("brainDir", brain.to_string_lossy().to_string());
        }
        o
    }

    fn find<'a>(quotas: &'a [Value], model: &str) -> Option<&'a Value> {
        quotas.iter().find(|q| q.s("model") == model)
    }

    #[test]
    fn telemetry_js_number_formatting() {
        assert_eq!(js_round(2.5), 3.0);
        assert_eq!(js_round(-2.5), -2.0);
        assert_eq!(to_fixed1(1.25), "1.3");
        assert_eq!(to_fixed1(1.75), "1.8");
        assert_eq!(to_fixed1(3.0), "3.0");
        assert_eq!(to_fixed1(0.35), "0.3");
        assert_eq!(format_tokens_compact(1_250_000.0), "1.3M");
        assert_eq!(format_tokens_compact(1_700_000.0), "1.7M");
        assert_eq!(format_tokens_compact(1_500.0), "2K");
        assert_eq!(format_tokens_compact(0.0), "0K");
        assert_eq!(format_duration_ms(26.0 * 3_600_000.0), "1d2h");
        assert_eq!(format_duration_ms(59.0 * 60_000.0), "59m");
        assert_eq!(format_duration_ms(120.0 * 60_000.0), "2h");
        assert_eq!(format_duration_ms(10_000.0), "已重置");
        assert_eq!(format_reset_countdown(&Value::Null, 0.0), "5h 滚动窗口");
        assert_eq!(format_reset_countdown(&json!(3600), 0.0), "1h后重置");
        assert_eq!(js_trim("\u{feff} x\r"), "x");
    }

    #[test]
    fn telemetry_parses_lines_with_lone_surrogates() {
        let line = r#"{"a":"cut \ud83d","b":"ok \ud83d\ude00","c":"\\ud83d","d":"\udc00x"}"#;
        assert!(serde_json::from_str::<Value>(line).is_err());
        let parsed = parse_json_line(line).expect("sanitised parse");
        assert_eq!(parsed.s("a"), "cut \u{fffd}");
        assert_eq!(parsed.s("b"), "ok \u{1f600}");
        assert_eq!(parsed.s("c"), "\\ud83d");
        assert_eq!(parsed.s("d"), "\u{fffd}x");
        assert!(parse_json_line("{not json").is_none());
    }

    /// Mirrors e2e test 10: Codex official rate limits, duplicate snapshots, stale models,
    /// Claude streaming duplicates.
    #[test]
    fn telemetry_codex_rate_limits_and_dedup() {
        let tmp = TempDir::new("t10");
        let codex_dir = tmp.dir("codex/2026/12/07");
        let claude_dir = tmp.dir("claude/proj-a");
        let now_ms = util::now_ms();
        let ten_mins_ago = iso_from_ms(now_ms - 600_000);
        let reset_at_sec = (now_ms + 3_600_000) / 1000;

        let token_count = json!({
            "timestamp": ten_mins_ago,
            "type": "event_msg",
            "payload": {
                "type": "token_count",
                "info": {
                    "total_token_usage": { "total_tokens": 15000 },
                    "last_token_usage": { "input_tokens": 12000, "output_tokens": 3000 }
                },
                "rate_limits": {
                    "primary": { "used_percent": 22, "window_minutes": 300, "resets_at": reset_at_sec },
                    "secondary": { "used_percent": 35, "window_minutes": 10080, "resets_at": reset_at_sec + 86400 }
                }
            }
        });
        write_lines(
            &codex_dir.join("rollout-test.jsonl"),
            &[
                json!({ "timestamp": ten_mins_ago, "type": "turn_context", "payload": { "model": "gpt-6.2-sol" } }),
                token_count.clone(),
                token_count,
            ],
        );

        // Stale >48h Codex file is ignored when a recent (<24h) model exists.
        let stale_ms = now_ms - 48 * 3_600_000;
        let stale_file = codex_dir.join("rollout-stale.jsonl");
        write_lines(
            &stale_file,
            &[json!({ "timestamp": iso_from_ms(stale_ms), "type": "turn_context", "payload": { "model": "gpt-old-stale" } })],
        );
        set_mtime(&stale_file, stale_ms);

        let claude_line = |output: i64| {
            json!({
                "timestamp": ten_mins_ago,
                "message": {
                    "id": "msg_dup_1",
                    "model": "claude-fable-5-2",
                    "usage": { "input_tokens": 1000, "cache_creation_input_tokens": 500, "output_tokens": output }
                }
            })
        };
        write_lines(&claude_dir.join("session-test.jsonl"), &[claude_line(50), claude_line(400)]);

        let telemetry =
            collect_local_telemetry(&opts(&tmp.0.join("claude"), &tmp.0.join("codex"), None, now_ms));
        let quotas = telemetry.arr("quotas");
        assert_eq!(quotas.len(), 2, "{telemetry}");

        let codex = find(quotas, "gpt-6.2-sol").expect("gpt-6.2-sol quota");
        assert_eq!(codex.s("quotaKind"), "provider");
        assert_eq!(codex.at("remainingPct"), &json!(78));
        assert_eq!(codex.s("remainingLabel"), "5h 余 78% · 7d 余 65%");
        assert!(codex.s("resetLabel").ends_with("后重置"), "{codex}");
        assert_eq!(codex.at("usageLastHourCalls"), &json!(1));
        assert_eq!(codex.at("usageLastHourTokens"), &json!(15000));
        assert_eq!(codex.s("provider"), "OpenAI Codex (实返)");
        assert_eq!(codex.s("source"), "codex-live");
        assert!(find(quotas, "gpt-old-stale").is_none(), "stale >24h model must be filtered out");
        assert_eq!(telemetry.at("primaryCodexModel"), &json!("gpt-6.2-sol"));
        assert_eq!(telemetry.at("primaryGeminiModel"), &Value::Null);

        let claude = find(quotas, "claude-fable-5-2").expect("claude quota");
        assert_eq!(claude.s("quotaKind"), "usage_only");
        assert_eq!(claude.at("remainingPct"), &Value::Null);
        assert_eq!(claude.at("usageLastHourCalls"), &json!(1));
        assert_eq!(claude.at("usageLastHourTokens"), &json!(1900));
        assert_eq!(claude.s("remainingLabel"), "5h 已用 2K");
        assert_eq!(
            claude.at("mergedModels"),
            &json!([{ "model": "claude-fable-5-2", "tokens5h": 1900 }])
        );
        // Key order is part of the wire format.
        let keys: Vec<&str> =
            claude.as_object().expect("row object").keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            [
                "model", "provider", "quotaKind", "remainingPct", "remainingLabel", "resetLabel",
                "usageLastHourTokens", "usageLastHourCalls", "hourlyBuckets", "source",
                "mergedModels"
            ]
        );
        assert_eq!(telemetry.at("claudeModels"), &json!(["claude-fable-5-2"]));
    }

    /// Mirrors e2e test 20: Antigravity `[quota]`, expired Codex window, one row per provider.
    #[test]
    fn claude_row_uses_official_percent_from_the_status_line_capture() {
        let tmp = TempDir::new("claude-limits");
        let now_ms: i64 = 1_800_000_000_000;
        let recent = util::iso_from_ms(now_ms - 60_000);
        let claude = tmp.0.join("claude");
        fs::create_dir_all(claude.join("p")).unwrap();
        fs::write(
            claude.join("p").join("s.jsonl"),
            json!({ "timestamp": recent, "message": { "id": "m1", "model": "claude-fable-5-2",
                "usage": { "input_tokens": 100, "output_tokens": 5 } } })
            .to_string(),
        )
        .unwrap();
        let limits = tmp.0.join("limits.json");
        let run = |five_reset: i64| {
            fs::write(
                &limits,
                json!({ "five_hour": { "used_percentage": 23.5, "resets_at": five_reset },
                        "seven_day": { "used_percentage": 41.2, "resets_at": now_ms / 1000 + 86_400 } })
                .to_string(),
            )
            .unwrap();
            let out = collect_local_telemetry(&json!({
                "claudeDir": claude.to_string_lossy(), "codexDir": tmp.0.join("none").to_string_lossy(),
                "claudeRateLimitsFile": limits.to_string_lossy(), "nowMs": now_ms }));
            out.arr("quotas")[0].clone()
        };
        let live = run(now_ms / 1000 + 3600);
        assert_eq!(live.s("quotaKind"), "provider");
        assert_eq!(live.at("remainingPct"), &json!(77));
        assert_eq!(live.s("remainingLabel"), "5h 余 77% · 7d 余 59%");
        assert_eq!(live.s("resetLabel"), "1h后重置");
        assert_eq!(live.s("provider"), "Anthropic (实返)");
        // Once the 5h window has reset the stored figure is stale: back to measured usage.
        let stale = run(now_ms / 1000 - 1);
        assert_eq!(stale.s("quotaKind"), "usage_only");
        assert_eq!(stale.at("remainingPct"), &Value::Null);
    }

    #[test]
    fn telemetry_antigravity_quota_expired_codex_and_single_claude_row() {
        let tmp = TempDir::new("t20");
        let codex_dir = tmp.dir("codex");
        let claude_dir = tmp.dir("claude");
        let brain_dir = tmp.dir("brain");
        let logs = tmp.dir("brain/conv-q1/.system_generated/logs");
        let now_ms = util::now_ms();
        let expired_reset_sec = (now_ms - 600_000) / 1000;
        let future_reset_iso = iso_from_ms(now_ms + 26 * 3_600_000);

        write_lines(
            &codex_dir.join("rollout-codex.jsonl"),
            &[
                json!({ "timestamp": iso_from_ms(now_ms - 3_600_000), "type": "turn_context", "payload": { "model": "gpt-6.2-sol" } }),
                json!({
                    "timestamp": iso_from_ms(now_ms - 3_600_000),
                    "type": "event_msg",
                    "payload": {
                        "type": "token_count",
                        "rate_limits": {
                            "primary": { "used_percent": 45, "resets_at": expired_reset_sec },
                            "secondary": { "used_percent": 12, "resets_at": (now_ms + 5 * 86_400_000) / 1000 }
                        }
                    }
                }),
            ],
        );
        write_lines(
            &logs.join("transcript_full.jsonl"),
            &[
                json!({
                    "type": "SYSTEM_MESSAGE",
                    "created_at": iso_from_ms(now_ms - 30_000),
                    "content": format!("[quota] model gemini-4-neon-high is low on quota (7% remaining, resets at {future_reset_iso})")
                }),
                json!({
                    "type": "PLANNER_RESPONSE",
                    "created_at": iso_from_ms(now_ms - 10_000),
                    "model": "gemini-4-neon-high",
                    "input_tokens": 4000,
                    "output_tokens": 1000,
                    "cache_read_tokens": 20000
                }),
            ],
        );
        write_lines(
            &claude_dir.join("c1.jsonl"),
            &[
                json!({
                    "timestamp": iso_from_ms(now_ms - 20_000),
                    "message": { "id": "m1", "model": "claude-fable-5-2", "usage": { "input_tokens": 10000, "output_tokens": 2000 } }
                }),
                json!({
                    "timestamp": iso_from_ms(now_ms - 15_000),
                    "message": { "id": "m2", "model": "claude-sonnet-5-5", "usage": { "input_tokens": 8000, "output_tokens": 1000 } }
                }),
            ],
        );

        let telemetry =
            collect_local_telemetry(&opts(&claude_dir, &codex_dir, Some(&brain_dir), now_ms));
        let quotas = telemetry.arr("quotas");
        // Was 4 rows in the Node version (two Claude rows); Claude is one row now.
        assert_eq!(quotas.len(), 3, "{telemetry}");
        assert_eq!(quotas[0].s("model"), "gpt-6.2-sol");
        assert_eq!(quotas[0].at("remainingPct"), &json!(100), "expired 5h window resets to 100%");
        assert_eq!(quotas[0].s("remainingLabel"), "5h 余 100% · 7d 余 88%");
        assert_eq!(quotas[0].s("resetLabel"), "5h 已重置");

        assert_eq!(quotas[1].s("model"), "gemini-4-neon-high");
        assert_eq!(quotas[1].at("remainingPct"), &json!(7));
        assert_eq!(quotas[1].s("resetLabel"), "1d2h后重置");
        assert_eq!(quotas[1].s("remainingLabel"), "官方余 7% · 1d2h后重置");
        assert_eq!(quotas[1].s("provider"), "Google Antigravity (实返)");
        assert_eq!(quotas[1].at("usageLastHourTokens"), &json!(5000));
        assert_eq!(quotas[1].at("usageLastHourCalls"), &json!(1));
        assert_eq!(quotas[1].at("hourlyBuckets"), &json!([0, 0, 0, 0, 0, 5]));

        // Was `claude-sonnet-5-5` (most recent) in the Node version; the merged row is named
        // after the model with the most 5h tokens.
        let claude = &quotas[2];
        assert_eq!(claude.s("model"), "claude-fable-5-2");
        assert_eq!(claude.at("remainingPct"), &Value::Null);
        assert_eq!(claude.s("provider"), "Anthropic (实测用量 · 无官方%)");
        assert_eq!(claude.s("quotaKind"), "usage_only");
        assert_eq!(claude.s("source"), "claude-live");
        assert_eq!(claude.s("remainingLabel"), "5h 已用 21K");
        assert_eq!(claude.s("resetLabel"), "Anthropic 本地未下发%");
        assert_eq!(claude.at("usageLastHourTokens"), &json!(21000));
        assert_eq!(claude.at("usageLastHourCalls"), &json!(2));
        assert_eq!(claude.at("hourlyBuckets"), &json!([0, 0, 0, 0, 0, 21]));
        assert_eq!(
            claude.at("mergedModels"),
            &json!([
                { "model": "claude-fable-5-2", "tokens5h": 12000 },
                { "model": "claude-sonnet-5-5", "tokens5h": 9000 }
            ])
        );
        // Recency order, as before.
        assert_eq!(telemetry.at("claudeModels"), &json!(["claude-sonnet-5-5", "claude-fable-5-2"]));
        assert_eq!(telemetry.at("primaryGeminiModel"), &json!("gemini-4-neon-high"));
        for q in quotas {
            assert!(q.get("providerGroup").is_none() && q.get("_lastSeenMs").is_none());
        }
    }

    #[test]
    fn telemetry_cache_reuses_unchanged_files_and_never_serves_stale() {
        let tmp = TempDir::new("cache");
        let claude_dir = tmp.dir("claude");
        let codex_dir = tmp.dir("codex");
        let now_ms = util::now_ms();
        let file = claude_dir.join("s.jsonl");
        let line = |id: &str, output: i64| {
            json!({
                "timestamp": iso_from_ms(now_ms - 60_000),
                "message": { "id": id, "model": "claude-fable-5-2", "usage": { "input_tokens": 100, "output_tokens": output } }
            })
        };
        write_lines(&file, &[line("a", 900)]);
        let options = opts(&claude_dir, &codex_dir, None, now_ms);
        let tokens = |t: &Value| t.arr("quotas")[0].at("usageLastHourTokens").clone();
        let entry = || lock(claude_cache()).get(&file).map(|(_, parsed)| Arc::clone(parsed));

        let first = collect_local_telemetry(&options);
        assert_eq!(tokens(&first), json!(1000));
        let cached_first = entry().expect("file is cached after the first pass");

        // Unchanged file: same parsed object, same result.
        let second = collect_local_telemetry(&options);
        assert_eq!(first, second);
        assert!(Arc::ptr_eq(&cached_first, &entry().expect("still cached")));

        // Appended: parsed again.
        write_lines(&file, &[line("a", 900), line("b", 400)]);
        let third = collect_local_telemetry(&options);
        assert_eq!(tokens(&third), json!(1500));
        assert!(!Arc::ptr_eq(&cached_first, &entry().expect("cached again")));

        // Rewritten with the same size but a different mtime: parsed again.
        write_lines(&file, &[line("a", 900), line("b", 500)]);
        set_mtime(&file, now_ms - 5_000);
        let fourth = collect_local_telemetry(&options);
        assert_eq!(tokens(&fourth), json!(1600));

        // Vanished: evicted, and no Claude row is left.
        fs::remove_file(&file).expect("remove fixture");
        let fifth = collect_local_telemetry(&options);
        assert!(fifth.arr("quotas").is_empty(), "{fifth}");
        assert!(entry().is_none(), "vanished file must leave the cache");
    }

    #[test]
    fn telemetry_antigravity_reads_only_the_tail() {
        let tmp = TempDir::new("tail");
        let claude_dir = tmp.dir("claude");
        let codex_dir = tmp.dir("codex");
        let brain_dir = tmp.dir("brain");
        let logs = tmp.dir("brain/conv/.system_generated/logs");
        let now_ms = util::now_ms();
        let quota = |model: &str, pct: i64| {
            json!({
                "type": "SYSTEM_MESSAGE",
                "created_at": iso_from_ms(now_ms - 30_000),
                "content": format!("[quota] model {model} is low on quota ({pct}% remaining)")
            })
            .to_string()
        };
        // An old notice, then more than 2 MiB of filler, then the notice that counts.
        let filler = json!({ "type": "NOISE", "content": "x".repeat(1024) }).to_string();
        let mut body = quota("gemini-out-of-window", 3);
        body.push('\n');
        for _ in 0..2200 {
            body.push_str(&filler);
            body.push('\n');
        }
        body.push_str(&quota("gemini-in-window", 42));
        body.push('\n');
        // Only the compact transcript exists: it is the fallback.
        fs::write(logs.join("transcript.jsonl"), body).expect("write fixture");

        let telemetry =
            collect_local_telemetry(&opts(&claude_dir, &codex_dir, Some(&brain_dir), now_ms));
        let quotas = telemetry.arr("quotas");
        assert_eq!(quotas.len(), 1, "{telemetry}");
        assert_eq!(quotas[0].s("model"), "gemini-in-window");
        assert_eq!(quotas[0].at("remainingPct"), &json!(42));
        assert_eq!(quotas[0].s("resetLabel"), "官方实返");
        assert_eq!(quotas[0].s("remainingLabel"), "官方余 42% · 官方实返");
    }

    #[test]
    fn telemetry_usage_only_rows_and_malformed_lines() {
        let tmp = TempDir::new("usage");
        let claude_dir = tmp.dir("claude");
        let codex_dir = tmp.dir("codex");
        let brain_dir = tmp.dir("brain");
        let logs = tmp.dir("brain/conv/.system_generated/logs");
        let now_ms = util::now_ms();
        let recent = iso_from_ms(now_ms - 25 * 60_000);

        // Codex without rate limits -> usage-only row; garbage lines are skipped.
        let mut codex = String::from("{broken\n\n[1,2,3]\nnull\n\"turn_context\"\n");
        for line in [
            json!({ "timestamp": recent, "type": "turn_context", "payload": { "model": "gpt-6.2-sol" } }),
            json!({ "timestamp": recent, "type": "event_msg", "payload": { "type": "token_count",
                "info": { "total_token_usage": { "total_tokens": 10 }, "last_token_usage": { "input_tokens": 1_200_000, "output_tokens": 50_000 } } } }),
            json!({ "timestamp": recent, "type": "event_msg", "payload": { "type": "token_count",
                "info": { "total_token_usage": { "total_tokens": 20 }, "last_token_usage": { "input_tokens": 400, "output_tokens": 100 } } } }),
        ] {
            codex.push_str(&line.to_string());
            codex.push('\n');
        }
        fs::write(codex_dir.join("r.jsonl"), codex).expect("write fixture");
        fs::write(codex_dir.join("binary.jsonl"), [0xffu8, 0xfe, b'\n', 0x00, b'{']).expect("write");

        // Antigravity usage without a quota notice.
        write_lines(
            &logs.join("transcript_full.jsonl"),
            &[json!({ "type": "PLANNER_RESPONSE", "created_at": recent, "model": " gemini-4-neon ",
                "input_tokens": 3000, "output_tokens": 600, "cache_read_tokens": 15 })],
        );

        // Claude: synthetic models are ignored, entries without an id are counted per line.
        write_lines(
            &claude_dir.join("c.jsonl"),
            &[
                json!({ "timestamp": recent, "message": { "model": "<synthetic>", "usage": { "input_tokens": 9, "output_tokens": 9 } } }),
                json!({ "timestamp": recent, "message": { "model": "claude-opus-5-5", "usage": { "input_tokens": 10, "output_tokens": 5, "cache_read_input_tokens": 1000 } } }),
                json!({ "timestamp": recent, "message": { "model": "claude-opus-5-5", "usage": { "input_tokens": 10, "output_tokens": 5 } } }),
                json!({ "timestamp": recent, "message": "not an object" }),
            ],
        );

        let telemetry =
            collect_local_telemetry(&opts(&claude_dir, &codex_dir, Some(&brain_dir), now_ms));
        let quotas = telemetry.arr("quotas");
        assert_eq!(quotas.len(), 3, "{telemetry}");

        assert_eq!(quotas[0].s("provider"), "OpenAI Codex (仅实测用量)");
        assert_eq!(quotas[0].s("quotaKind"), "usage_only");
        assert_eq!(quotas[0].at("remainingPct"), &Value::Null);
        assert_eq!(quotas[0].s("remainingLabel"), "5h 1.3M tok");
        assert_eq!(quotas[0].s("resetLabel"), "未返回剩余%");
        assert_eq!(quotas[0].at("usageLastHourTokens"), &json!(1_250_500));
        assert_eq!(quotas[0].at("usageLastHourCalls"), &json!(2));
        // 25 minutes ago -> third bucket from the right; each call rounds to K separately.
        assert_eq!(quotas[0].at("hourlyBuckets"), &json!([0, 0, 0, 1251, 0, 0]));

        assert_eq!(quotas[1].s("model"), "gemini-4-neon");
        assert_eq!(quotas[1].s("provider"), "Google Antigravity (实测用量)");
        assert_eq!(quotas[1].s("remainingLabel"), "5h 4K tok");
        assert_eq!(quotas[1].s("resetLabel"), "未触发低额告警");

        assert_eq!(quotas[2].s("model"), "claude-opus-5-5");
        assert_eq!(quotas[2].at("usageLastHourCalls"), &json!(2));
        assert_eq!(quotas[2].at("usageLastHourTokens"), &json!(30));
        assert_eq!(quotas[2].at("mergedModels"), &json!([{ "model": "claude-opus-5-5", "tokens5h": 130 }]));
    }

    #[test]
    fn telemetry_sync_fills_models_and_broadcasts_only_on_change() {
        let tmp = TempDir::new("sync");
        let claude_dir = tmp.dir("claude");
        let codex_dir = tmp.dir("codex");
        let now_ms = util::now_ms();
        let recent = iso_from_ms(now_ms - 60_000);
        write_lines(
            &codex_dir.join("r.jsonl"),
            &[
                json!({ "timestamp": recent, "type": "turn_context", "payload": { "model": "gpt-6.2-sol" } }),
                json!({ "timestamp": recent, "type": "event_msg", "payload": { "type": "token_count",
                    "rate_limits": { "primary": { "used_percent": 10 } } } }),
            ],
        );
        write_lines(
            &claude_dir.join("c.jsonl"),
            &[
                json!({ "timestamp": recent, "message": { "id": "m1", "model": "claude-sonnet-5-5", "usage": { "input_tokens": 9000, "output_tokens": 1 } } }),
                json!({ "timestamp": recent, "message": { "id": "m2", "model": "claude-fable-5-2", "usage": { "input_tokens": 500, "output_tokens": 1 } } }),
            ],
        );
        let options = opts(&claude_dir, &codex_dir, None, now_ms);

        let mut state = crate::store::create_seed_state();
        state.arr_mut("agents").push(json!({ "id": "agent-nova", "role": "sub", "model": "Gemini 3 Pro" }));
        state.arr_mut("modelQuotas").push(json!({
            "model": "gpt-6.2-sol", "provider": "OpenAI", "quotaKind": "provider", "remainingPct": 61,
            "source": "provider-header", "usageLastHourTokens": 77, "hourlyBuckets": [0, 0, 0, 0, 0, 9]
        }));
        state.arr_mut("modelQuotas").push(json!({
            "model": "other-header-model", "quotaKind": "provider", "source": "provider-header"
        }));
        let mut store = Store::in_memory(state);
        let events = store.subscribe();

        let first = sync_local_telemetry_into_store(&mut store, &options);
        assert_eq!(first.at("synced"), &json!(true));
        assert_eq!(first.at("changed"), &json!(true));
        assert_eq!(events.try_iter().count(), 1, "one state broadcast");

        let quotas = store.state.arr("modelQuotas");
        assert_eq!(quotas.len(), 3);
        // Header row wins over the local Codex row but keeps live usage when there is none.
        assert_eq!(quotas[0].s("source"), "provider-header");
        assert_eq!(quotas[0].at("remainingPct"), &json!(61));
        assert_eq!(quotas[0].at("usageLastHourTokens"), &json!(77));
        assert_eq!(quotas[0].at("usageLastHourCalls"), &json!(0));
        assert_eq!(quotas[0].at("hourlyBuckets"), &json!([0, 0, 0, 0, 0, 9]));
        assert_eq!(quotas[0].s("resetLabel"), "5h 滚动窗口");
        assert_eq!(quotas[1].s("model"), "claude-sonnet-5-5");
        assert_eq!(quotas[2].s("model"), "other-header-model");
        assert_eq!(first.at("modelQuotas"), store.state.at("modelQuotas"));

        // Empty seed model names are filled from the merged Claude row / Codex.
        let models = store.state.at("llmConfig").at("models");
        assert_eq!(models, &json!({ "flagship": "claude-fable-5-2", "balanced": "gpt-6.2-sol", "fast": "claude-sonnet-5-5" }));
        let agents = store.state.arr("agents");
        assert_eq!(agents[0].s("model"), "unknown", "real master model is left alone");
        assert_eq!(agents[1].s("model"), "gpt-6.2-sol", "old seed placeholder is replaced");

        // Nothing changed on disk and the clock is pinned: no second broadcast.
        let second = sync_local_telemetry_into_store(&mut store, &options);
        assert_eq!(second.at("synced"), &json!(true));
        assert_eq!(second.at("changed"), &json!(false));
        assert_eq!(events.try_iter().count(), 0, "no broadcast without a change");

        // A user-chosen model is never overwritten.
        let mut cfg = store.state.at("llmConfig").clone();
        cfg.set("models", json!({ "flagship": "my-model", "balanced": "", "fast": "Gemini 3 Flash" }));
        store.state.set("llmConfig", cfg);
        sync_local_telemetry_into_store(&mut store, &options);
        assert_eq!(
            store.state.at("llmConfig").at("models"),
            &json!({ "flagship": "my-model", "balanced": "gpt-6.2-sol", "fast": "claude-sonnet-5-5" })
        );

        // No telemetry at all: nothing is touched.
        let empty = tmp.dir("empty");
        let none = sync_local_telemetry_into_store(&mut store, &opts(&empty, &empty, None, now_ms));
        assert_eq!(none.at("synced"), &json!(false));
        assert_eq!(none.at("changed"), &json!(false));
        assert_eq!(none.at("modelQuotas"), store.state.at("modelQuotas"));
        assert_eq!(events.try_iter().count(), 1, "only the llmConfig change above broadcast");
    }

    #[test]
    fn telemetry_file_selection_matches_node_rules() {
        let tmp = TempDir::new("list");
        let root = tmp.dir("root");
        let nested = tmp.dir("root/a/b");
        let now_ms = util::now_ms();
        let day = 86_400_000i64;
        for (dir, name, age_ms) in [
            (&root, "new.jsonl", 1_000),
            (&nested, "old1.jsonl", 2 * day),
            (&nested, "old2.jsonl", 3 * day),
            (&root, "old3.jsonl", 4 * day),
            (&root, "old4.jsonl", 5 * day),
            (&root, "skip.txt", 1_000),
        ] {
            let path = dir.join(name);
            fs::write(&path, "{}\n").expect("write fixture");
            set_mtime(&path, now_ms - age_ms);
        }
        let names = |files: Vec<FileInfo>| -> Vec<String> {
            files
                .iter()
                .map(|f| f.path.file_name().unwrap_or_default().to_string_lossy().to_string())
                .collect()
        };
        // Fewer than 4 recent files: fall back to the newest max(4, min(max, n)).
        assert_eq!(
            names(list_recent_jsonl_files(Some(&root), 2, now_ms as f64)),
            ["new.jsonl", "old1.jsonl", "old2.jsonl", "old3.jsonl"]
        );
        // Enough recent files (seen from 4.5 days earlier every file is "recent"): only
        // those, capped at the limit.
        let earlier = (now_ms - 4 * day - day / 2) as f64;
        assert_eq!(
            names(list_recent_jsonl_files(Some(&root), 3, earlier)),
            ["new.jsonl", "old1.jsonl", "old2.jsonl"]
        );
        assert!(list_recent_jsonl_files(Some(&tmp.0.join("missing")), 4, now_ms as f64).is_empty());
        assert!(list_recent_jsonl_files(None, 4, now_ms as f64).is_empty());
    }

    /// Manual comparison against the Node implementation on real logs:
    /// `VP_TEL_OPTS='{"nowMs":...}' cargo test telemetry_dump -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn telemetry_dump() {
        let options: Value = std::env::var("VP_TEL_OPTS")
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_else(|| json!({}));
        let started = std::time::Instant::now();
        let cold = collect_local_telemetry(&options);
        let cold_ms = started.elapsed().as_millis();
        let started = std::time::Instant::now();
        let warm = collect_local_telemetry(&options);
        let warm_ms = started.elapsed().as_millis();
        if options.get("nowMs").is_some() {
            assert_eq!(cold, warm);
        }
        eprintln!("cold {cold_ms} ms, warm {warm_ms} ms");
        println!("{}", serde_json::to_string_pretty(&cold).unwrap_or_default());
    }
}
