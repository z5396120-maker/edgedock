//! Cache-aware master/sub-agent dispatch advisor (port of `server/cache-dispatch.mjs`).
//!
//! Two deliberate differences from the JS:
//! * `evaluate_cache_dispatch` no longer recommends `spawn_*` on the strength of an *assumed*
//!   main-context size: without a caller-supplied `cMain` it leans to `solo` unless the task is
//!   clearly heavy, and always says which value it assumed (`mainContextSource`, `reason`).
//! * `calibrate_cache_profile` keeps a per-file summary cache (keyed by mtime + size), so a
//!   recalibration only re-reads logs that changed instead of every `.jsonl` under
//!   `~/.claude/projects`. The resulting profile is the same as a full scan.

use crate::router::{classify_model_tier, infer_provider_peer, js_round, js_string, js_string_or_empty};
use crate::util::{home_dir, now_ms, num, parse_iso_ms, to_num, truthy, V};
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;

macro_rules! static_re {
    ($pat:expr) => {{
        static R: OnceLock<Regex> = OnceLock::new();
        R.get_or_init(|| Regex::new($pat).expect("valid static regex"))
    }};
}

const COMPACTION_CEILING: f64 = 180_000.0;
const FIVE_MIN_MS: i64 = 5 * 60 * 1000;
const CALIBRATION_TTL_MS: i64 = 60_000;

/// Without a caller-supplied `cMain`, a spawn recommendation is only kept for tasks at least
/// this heavy (or flagged heavy-IO / `complex`).
const HEAVY_DIRTY_TOKENS: f64 = 60_000.0;
const HEAVY_TURNS: f64 = 25.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CachePricing {
    pub write_mult: f64,
    pub read_mult: f64,
    pub out_mult: f64,
    pub ttl_ms: i64,
}

const ANTHROPIC_PRICING: CachePricing =
    CachePricing { write_mult: 1.25, read_mult: 0.1, out_mult: 5.0, ttl_ms: FIVE_MIN_MS };
const OPENAI_PRICING: CachePricing =
    CachePricing { write_mult: 1.0, read_mult: 0.25, out_mult: 4.0, ttl_ms: 10 * 60 * 1000 };
const GEMINI_PRICING: CachePricing =
    CachePricing { write_mult: 1.0, read_mult: 0.25, out_mult: 4.0, ttl_ms: FIVE_MIN_MS };
const LOCAL_PRICING: CachePricing =
    CachePricing { write_mult: 0.0, read_mult: 0.0, out_mult: 0.0, ttl_ms: 60 * 60 * 1000 };

/// JS `PROVIDER_CACHE_PRICING[peer]`.
pub fn provider_cache_pricing(peer: &str) -> Option<CachePricing> {
    match peer {
        "anthropic" | "claude" => Some(ANTHROPIC_PRICING),
        "openai" | "codex" => Some(OPENAI_PRICING),
        "gemini" => Some(GEMINI_PRICING),
        "local" => Some(LOCAL_PRICING),
        _ => None,
    }
}

/// JS `DEFAULT_CALIBRATION` (a fresh copy).
pub fn default_calibration() -> Value {
    json!({
        "p0Full": 49_500,
        "p0Light": 4_200,
        "warmTurn1Cost": 21_800,
        "coldTurn1Cost": 62_000,
        "alpha": 0.62,
        "summaryShort": 720,
        "summaryLong": 1_450,
        "liveMainContext": 30_000,
        "liveMainModel": null,
        "warmModels": [],
        "sampleCount": 0,
        "source": "default",
    })
}

/// JS `+x.toFixed(digits)`: rounds on the exact decimal expansion, ties away from zero.
fn to_fixed(x: f64, digits: usize) -> f64 {
    if !x.is_finite() {
        return x;
    }
    let exact = format!("{:.40}", x.abs());
    let (int_part, frac_part) = exact.split_once('.').unwrap_or((exact.as_str(), ""));
    let mut digits_vec: Vec<u8> = int_part
        .bytes()
        .chain(frac_part.bytes().take(digits))
        .map(|b| b.saturating_sub(b'0'))
        .collect();
    let round_up = frac_part.as_bytes().get(digits).map(|b| *b >= b'5').unwrap_or(false);
    if round_up {
        let mut i = digits_vec.len();
        loop {
            if i == 0 {
                digits_vec.insert(0, 1);
                break;
            }
            i -= 1;
            if digits_vec[i] == 9 {
                digits_vec[i] = 0;
            } else {
                digits_vec[i] += 1;
                break;
            }
        }
    }
    let split = digits_vec.len().saturating_sub(digits);
    let mut text: String = digits_vec[..split].iter().map(|d| (b'0' + d) as char).collect();
    if text.is_empty() {
        text.push('0');
    }
    if digits > 0 {
        text.push('.');
        text.extend(digits_vec[split..].iter().map(|d| (b'0' + d) as char));
    }
    let magnitude = text.parse::<f64>().unwrap_or(x.abs());
    if x < 0.0 {
        -magnitude
    } else {
        magnitude
    }
}

fn median(values: &[f64], fallback: f64) -> f64 {
    if values.is_empty() {
        return fallback;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let mid = sorted.len() / 2;
    if sorted.len() % 2 == 1 {
        sorted[mid]
    } else {
        (sorted[mid - 1] + sorted[mid]) / 2.0
    }
}

pub fn get_model_price_factor(model_name: &str, provider: &str) -> f64 {
    let peer = infer_provider_peer(model_name, provider);
    if peer == "local" || provider.to_lowercase() == "local" {
        return 0.0;
    }
    let m = model_name.to_lowercase();
    if static_re!(r"(flash-lite|nano)").is_match(&m) {
        return 0.1;
    }
    match classify_model_tier(model_name) {
        "simple" => {
            if peer == "gemini" {
                0.25
            } else {
                0.2
            }
        }
        "complex" => 1.0,
        _ => 0.6,
    }
}

pub fn get_provider_pricing(model_name: &str, provider: &str) -> CachePricing {
    provider_cache_pricing(&infer_provider_peer(model_name, provider)).unwrap_or(ANTHROPIC_PRICING)
}

// ---------------------------------------------------------------------------------------------
// Calibration from local Claude logs
// ---------------------------------------------------------------------------------------------

/// What calibration needs from one `.jsonl` log (first turn, last turn, sums).
#[derive(Clone, Debug)]
struct FileSummary {
    turns: f64,
    first_total: f64,
    first_cache_read: f64,
    first_cache_write: f64,
    first_input: f64,
    last_ts: i64,
    last_model: String,
    last_total: f64,
    last_output: f64,
    sum_cache_write: f64,
    sum_total: f64,
}

struct CachedFile {
    mtime: Option<SystemTime>,
    len: u64,
    summary: Option<FileSummary>,
}

#[derive(Default)]
struct CalibrationCache {
    files: HashMap<PathBuf, CachedFile>,
}

/// The last calibration of the user's own logs, and whether a new one is being made.
static PROFILE: Mutex<Option<(Value, i64)>> = Mutex::new(None);
static CALIBRATING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn calibration_cache() -> &'static Mutex<CalibrationCache> {
    static CACHE: OnceLock<Mutex<CalibrationCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(CalibrationCache::default()))
}

fn walk_jsonl(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else { continue };
        let full = entry.path();
        if file_type.is_dir() {
            walk_jsonl(&full, out);
        } else if file_type.is_file() && entry.file_name().to_string_lossy().ends_with(".jsonl") {
            out.push(full);
        }
    }
}

/// JS `Number(u.field || 0)`.
fn usage_num(usage: &Value, key: &str) -> f64 {
    let raw = usage.at(key);
    if truthy(raw) {
        let f = to_num(raw);
        if f.is_nan() {
            0.0
        } else {
            f
        }
    } else {
        0.0
    }
}

/// Streams one log and folds its deduplicated assistant turns into a summary.
fn summarize_claude_jsonl(path: &Path) -> Option<FileSummary> {
    let file = std::fs::File::open(path).ok()?;
    let mut reader = std::io::BufReader::new(file);
    let mut seen: HashSet<String> = HashSet::new();
    let mut summary: Option<FileSummary> = None;
    let mut buf: Vec<u8> = Vec::new();
    loop {
        buf.clear();
        match reader.read_until(b'\n', &mut buf) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let line = String::from_utf8_lossy(&buf);
        if !line.contains("\"usage\"") {
            continue;
        }
        let Ok(obj) = serde_json::from_str::<Value>(line.trim_end_matches(['\n', '\r'])) else {
            continue;
        };
        let msg = obj.at("message");
        if !truthy(msg) || msg.s("role") != "assistant" || !msg.t("usage") {
            continue;
        }
        let msg_id = if msg.t("id") { msg.at("id") } else { obj.at("uuid") };
        if truthy(msg_id) {
            let key = msg_id.to_string();
            if seen.contains(&key) {
                continue;
            }
            seen.insert(key);
        }

        let usage = msg.at("usage");
        let input = usage_num(usage, "input_tokens");
        let cache_write = usage_num(usage, "cache_creation_input_tokens");
        let cache_read = usage_num(usage, "cache_read_input_tokens");
        let output = usage_num(usage, "output_tokens");
        let total = input + cache_write + cache_read;
        if total == 0.0 && output == 0.0 {
            continue;
        }
        let ts = parse_iso_ms(obj.s("timestamp")).unwrap_or(0);
        let model = if msg.t("model") { js_string(msg.at("model")) } else { "unknown".to_string() };

        match summary.as_mut() {
            None => {
                summary = Some(FileSummary {
                    turns: 1.0,
                    first_total: total,
                    first_cache_read: cache_read,
                    first_cache_write: cache_write,
                    first_input: input,
                    last_ts: ts,
                    last_model: model,
                    last_total: total,
                    last_output: output,
                    sum_cache_write: cache_write,
                    sum_total: total,
                });
            }
            Some(s) => {
                s.turns += 1.0;
                s.last_ts = ts;
                s.last_model = model;
                s.last_total = total;
                s.last_output = output;
                s.sum_cache_write += cache_write;
                s.sum_total += total;
            }
        }
    }
    summary
}

/// Summary of one log, re-read only when its mtime or size changed since the last look.
fn cached_summary(cache: &mut CalibrationCache, path: &Path) -> Option<FileSummary> {
    let meta = std::fs::metadata(path).ok();
    let mtime = meta.as_ref().and_then(|m| m.modified().ok());
    let len = meta.as_ref().map(|m| m.len()).unwrap_or(0);
    if let Some(hit) = cache.files.get(path) {
        if mtime.is_some() && hit.mtime == mtime && hit.len == len {
            return hit.summary.clone();
        }
    }
    let summary = summarize_claude_jsonl(path);
    cache.files.insert(path.to_path_buf(), CachedFile { mtime, len, summary: summary.clone() });
    summary
}

/// `options`: `{ nowMs, force, claudeDir }`. Honours `EDGEDOCK_DISABLE_LOCAL_TELEMETRY=1` and
/// `NODE_ENV=test` (defaults only) unless an explicit `claudeDir` is given.
///
/// Reading the user's logs can take many seconds (one long session alone may be 200 MB), so a
/// request never waits for it: it gets the last result, or the defaults, and a new one is made
/// on its own thread.
pub fn calibrate_cache_profile(options: &Value) -> Value {
    let now = if options.t("nowMs") { options.n("nowMs") as i64 } else { now_ms() };
    let force = options.t("force");
    let explicit_dir = options.opt_s("claudeDir");
    let disable_local = explicit_dir.is_none()
        && (std::env::var("EDGEDOCK_DISABLE_LOCAL_TELEMETRY").map(|v| v == "1").unwrap_or(false)
            || std::env::var("NODE_ENV").map(|v| v == "test").unwrap_or(false));
    if disable_local {
        return default_calibration();
    }

    if !force && explicit_dir.is_none() {
        let last = PROFILE.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let fresh = last.as_ref().is_some_and(|(_, at)| now - *at < CALIBRATION_TTL_MS);
        if !fresh && !CALIBRATING.swap(true, std::sync::atomic::Ordering::SeqCst) {
            std::thread::spawn(|| {
                let _ = std::panic::catch_unwind(|| calibrate_cache_profile(&json!({ "force": true })));
                CALIBRATING.store(false, std::sync::atomic::Ordering::SeqCst);
            });
        }
        return last.map(|(profile, _)| profile).unwrap_or_else(default_calibration);
    }
    let mut cache = calibration_cache().lock().unwrap_or_else(|e| e.into_inner());

    let claude_dir = match explicit_dir {
        Some(dir) => PathBuf::from(dir),
        None => home_dir().join(".claude").join("projects"),
    };
    let mut files: Vec<PathBuf> = Vec::new();
    walk_jsonl(&claude_dir, &mut files);
    // Forget logs that disappeared from this directory.
    let present: HashSet<&PathBuf> = files.iter().collect();
    cache.files.retain(|path, _| !path.starts_with(&claude_dir) || present.contains(path));
    if files.is_empty() {
        return default_calibration();
    }

    let defaults = default_calibration();
    let mut full_p0s: Vec<f64> = Vec::new();
    let mut light_p0s: Vec<f64> = Vec::new();
    let mut warm_turn1s: Vec<f64> = Vec::new();
    let mut cold_turn1s: Vec<f64> = Vec::new();
    let mut alphas: Vec<f64> = Vec::new();
    let mut short_summaries: Vec<f64> = Vec::new();
    let mut long_summaries: Vec<f64> = Vec::new();
    let mut warm_models: Vec<String> = Vec::new();

    let mut latest_main_ts: i64 = 0;
    let mut live_main_context = defaults.n("liveMainContext");
    let mut live_main_model: Option<String> = None;
    let mut sub_sample_count: i64 = 0;
    let sub_marker = format!("{0}subagents{0}", std::path::MAIN_SEPARATOR);

    for file in &files {
        let is_sub = file.to_string_lossy().contains(&sub_marker);
        let Some(s) = cached_summary(&mut cache, file) else { continue };

        if s.last_ts > 0 && now - s.last_ts <= FIVE_MIN_MS && !s.last_model.is_empty() {
            if !warm_models.contains(&s.last_model) {
                warm_models.push(s.last_model.clone());
            }
        }

        if !is_sub {
            if s.last_ts > latest_main_ts && s.last_total > 0.0 {
                latest_main_ts = s.last_ts;
                live_main_context = s.last_total;
                live_main_model = Some(s.last_model.clone());
            }
            continue;
        }

        sub_sample_count += 1;
        let p0 = s.first_total;
        let has_full_tools = p0 > 15_000.0;
        let is_warm = s.first_cache_read > 10_000.0;
        let cold_write = s.first_cache_write + s.first_input;
        let context_growth = (s.last_total - s.first_total).max(0.0);
        let d = context_growth.max(s.sum_cache_write - cold_write).max(0.0);
        let eff_d = d.min(COMPACTION_CEILING);
        let avg_ctx = s.sum_total / s.turns;

        if has_full_tools {
            full_p0s.push(p0);
            if is_warm {
                warm_turn1s.push(0.1 * s.first_cache_read + 1.25 * (p0 - s.first_cache_read).max(0.0));
            } else {
                cold_turn1s.push(1.25 * p0);
            }
        } else if p0 > 500.0 {
            light_p0s.push(p0);
        }

        if eff_d > 5_000.0 {
            alphas.push(((avg_ctx - p0) / eff_d).max(0.2).min(1.0));
        }
        let final_out = s.last_output.max(0.0);
        if s.turns <= 12.0 {
            short_summaries.push(final_out);
        } else {
            long_summaries.push(final_out);
        }
    }

    let profile = json!({
        "p0Full": num(js_round(median(&full_p0s, defaults.n("p0Full")))),
        "p0Light": num(js_round(median(&light_p0s, defaults.n("p0Light")))),
        "warmTurn1Cost": num(js_round(median(&warm_turn1s, defaults.n("warmTurn1Cost")))),
        "coldTurn1Cost": num(js_round(median(&cold_turn1s, defaults.n("coldTurn1Cost")))),
        "alpha": num(to_fixed(median(&alphas, defaults.n("alpha")), 2)),
        "summaryShort": num(js_round(median(&short_summaries, defaults.n("summaryShort")))),
        "summaryLong": num(js_round(median(&long_summaries, defaults.n("summaryLong")))),
        "liveMainContext": num(live_main_context),
        "liveMainModel": live_main_model,
        "warmModels": warm_models,
        "sampleCount": sub_sample_count,
        "source": if sub_sample_count > 0 { "local-calibrated" } else { "default" },
    });

    if explicit_dir.is_none() {
        *PROFILE.lock().unwrap_or_else(|e| e.into_inner()) = Some((profile.clone(), now));
    }
    profile
}

// ---------------------------------------------------------------------------------------------
// Workload estimate and cost model
// ---------------------------------------------------------------------------------------------

/// Pre-execution workload estimator: infers expected dirty context and turn count purely from
/// observable pre-launch signals.
/// `options`: `{ title = '', steps = [], difficulty = 'medium', filesCount = null,
/// hasLogsOrSearch = null, hasFullTools = true }`.
pub fn estimate_task_workload(options: &Value) -> Value {
    let title = match options.get("title") {
        None => String::new(),
        Some(v) => js_string(v),
    };
    let steps = options.at("steps").as_array();
    let step_titles = steps
        .map(|list| {
            list.iter()
                .map(|s| if s.is_string() { js_string(s) } else { js_string_or_empty(s.at("title")) })
                .collect::<Vec<_>>()
                .join(" ")
        })
        .unwrap_or_default();
    let combined = format!("{title} {step_titles}").to_lowercase();
    let step_count = steps.map(|l| l.len()).filter(|n| *n > 0).unwrap_or(1) as f64;
    let difficulty = match options.get("difficulty") {
        None => "medium",
        Some(v) => v.as_str().unwrap_or(""),
    };

    let heavy_io_signal = options.at("hasLogsOrSearch") == &Value::Bool(true)
        || static_re!(
            r"(test|e2e|回归|全量|日志|log|search|grep|scan|audit|排查|梳理|调研|refactor|重构|迁移|benchmark)"
        )
        .is_match(&combined);
    let tiny_edit_signal =
        static_re!(r"(typo|rename|文案|注释|readme|单行|小改|微调|hotfix|版本号)").is_match(&combined)
            && !heavy_io_signal;

    let (mut est_turns, mut est_dirty_tokens): (f64, f64);
    if tiny_edit_signal && step_count <= 2.0 {
        est_turns = 3.0;
        est_dirty_tokens = 6_000.0;
    } else if heavy_io_signal {
        est_turns = (step_count * 6.0).max(10.0).min(45.0);
        est_dirty_tokens = (step_count * 18_000.0).max(35_000.0).min(140_000.0);
    } else if difficulty == "complex" || step_count >= 5.0 {
        est_turns = (step_count * 5.0).max(12.0).min(40.0);
        est_dirty_tokens = (step_count * 14_000.0).max(30_000.0).min(120_000.0);
    } else if difficulty == "simple" && step_count <= 2.0 {
        est_turns = 5.0;
        est_dirty_tokens = 10_000.0;
    } else {
        est_turns = (step_count * 4.0).max(6.0).min(25.0);
        est_dirty_tokens = (step_count * 9_000.0).max(18_000.0).min(80_000.0);
    }

    if let Some(files_count) = options.opt_n("filesCount").filter(|f| *f > 0.0) {
        est_dirty_tokens = est_dirty_tokens.max((files_count * 4_500.0).min(150_000.0));
        est_turns = est_turns.max((files_count * 2.0 + 2.0).min(45.0));
    }

    let r_after = (step_count * 3.0).max(2.0);
    let has_full_tools = match options.get("hasFullTools") {
        None => true,
        Some(v) => truthy(v),
    };

    json!({
        "estTurns": num(est_turns),
        "estDirtyTokens": num(est_dirty_tokens),
        "rAfter": num(r_after),
        "hasFullTools": has_full_tools,
        "heavyIoSignal": heavy_io_signal,
    })
}

/// JS `Number(v) || fallback`.
fn num_or(v: &Value, fallback: f64) -> f64 {
    let f = to_num(v);
    if f.is_nan() || f == 0.0 {
        fallback
    } else {
        f
    }
}

/// String option with a JS destructuring default (applies only when the key is absent).
fn str_or(options: &Value, key: &str, default: &str) -> String {
    match options.get(key) {
        None => default.to_string(),
        Some(v) => js_string_or_empty(v),
    }
}

/// v4 physics-exact cache-aware cost model: equivalent input-token cost of Main-Solo vs
/// Sub-Agent dispatch.
/// `options`: `{ cMain, rAfter, estDirtyTokens, estTurns, parentModel = 'claude-opus',
/// parentProvider = 'anthropic', subModel = 'claude-sonnet', subProvider = 'anthropic',
/// isWarmPrefix = false, hasFullTools = true, calibration = DEFAULT_CALIBRATION }`.
pub fn compute_v4_dispatch_costs(options: &Value) -> Value {
    let t = num_or(options.at("estTurns"), 1.0).max(1.0);
    let d = num_or(options.at("estDirtyTokens"), 0.0).max(0.0);
    let eff_d = d.min(COMPACTION_CEILING);
    let main_ctx = num_or(options.at("cMain"), 0.0).max(0.0);
    let rem_turns = num_or(options.at("rAfter"), 0.0).max(0.0);

    let parent_model = str_or(options, "parentModel", "claude-opus");
    let parent_provider = str_or(options, "parentProvider", "anthropic");
    let sub_model = str_or(options, "subModel", "claude-sonnet");
    let sub_provider = str_or(options, "subProvider", "anthropic");
    let is_warm_prefix = options.t("isWarmPrefix");
    let has_full_tools = match options.get("hasFullTools") {
        None => true,
        Some(v) => truthy(v),
    };
    let default_cal;
    let calibration = match options.get("calibration") {
        Some(c) => c,
        None => {
            default_cal = default_calibration();
            &default_cal
        }
    };

    let parent_factor = get_model_price_factor(&parent_model, &parent_provider).max(0.2);
    let sub_factor = get_model_price_factor(&sub_model, &sub_provider);
    let parent_pricing = get_provider_pricing(&parent_model, &parent_provider);
    let sub_pricing = get_provider_pricing(&sub_model, &sub_provider);

    let p0 = if has_full_tools { calibration.n("p0Full") } else { calibration.n("p0Light") };
    let alpha = calibration.n("alpha");
    let est_summary =
        if t <= 12.0 { calibration.n("summaryShort") } else { calibration.n("summaryLong") };

    let turn1_prefix_cost = if sub_factor == 0.0 {
        0.0
    } else if has_full_tools && sub_pricing.write_mult == 1.25 && sub_pricing.read_mult == 0.1 {
        if is_warm_prefix {
            calibration.n("warmTurn1Cost")
        } else {
            calibration.n("coldTurn1Cost")
        }
    } else {
        let shared_warm = if is_warm_prefix { (p0 * 0.7).min(35_000.0) } else { 0.0 };
        sub_pricing.read_mult * shared_warm + sub_pricing.write_mult * (p0 - shared_warm).max(0.0)
    };

    let later_turns = (t - 1.0).max(0.0);
    let sub_cost = sub_factor
        * (turn1_prefix_cost
            + sub_pricing.write_mult * d
            + sub_pricing.read_mult * (p0 + alpha * eff_d) * later_turns
            + sub_pricing.out_mult * est_summary)
        + parent_factor * parent_pricing.write_mult * est_summary;

    let solo_cost = parent_factor
        * (parent_pricing.write_mult * d
            + parent_pricing.read_mult * (main_ctx + alpha * eff_d) * later_turns
            + parent_pricing.read_mult * eff_d * rem_turns
            + parent_pricing.out_mult * est_summary);

    let savings_pct =
        if solo_cost > 0.0 { to_fixed(((solo_cost - sub_cost) / solo_cost) * 100.0, 1) } else { 0.0 };

    json!({
        "soloCost": num(solo_cost),
        "subCost": num(sub_cost),
        "soloCostK": num(to_fixed(solo_cost / 1000.0, 1)),
        "subCostK": num(to_fixed(sub_cost / 1000.0, 1)),
        "savingsPct": num(savings_pct),
        "recommendSub": sub_cost < solo_cost,
        "subFactor": num(sub_factor),
        "parentFactor": num(parent_factor),
    })
}

/// `options` is the JS options object: `routing`, `difficulty`, `title`, `steps`, `filesCount`,
/// `hasLogsOrSearch`, `hasFullTools`, `cMain`, `estDirtyTokens`, `estTurns`, `rAfter`,
/// `parentModel`, `subModel`, `subProvider`, `isWarmPrefix`, `calibration`, plus the
/// calibration options `nowMs`, `force`, `claudeDir`.
pub fn evaluate_cache_dispatch(state: &Value, options: &Value) -> Value {
    let calibration = if options.t("calibration") {
        options.at("calibration").clone()
    } else {
        calibrate_cache_profile(options)
    };

    let mut workload = estimate_task_workload(options);
    for key in ["estDirtyTokens", "estTurns", "rAfter"] {
        if let Some(v) = options.get(key) {
            workload.set(key, num(to_num(v)));
        }
    }

    let agents = state.arr("agents");
    let master = agents.iter().find(|a| a.s("role") == "master").or_else(|| agents.first());
    let master_model = master.map(|m| m.at("model")).unwrap_or(&Value::Null);
    let parent_model_value: Value = [options.at("parentModel"), calibration.at("liveMainModel"), master_model]
        .into_iter()
        .find(|v| truthy(v))
        .cloned()
        .unwrap_or_else(|| json!("claude-opus"));
    let parent_model = js_string(&parent_model_value);
    let parent_provider = infer_provider_peer(&parent_model, "");

    // `cMain` is evidence only when the caller supplied a real number; otherwise the value is an
    // assumption (the default, or whatever Claude session last wrote a log on this machine).
    let c_main_given = options.opt_n("cMain");
    let c_main = c_main_given.unwrap_or_else(|| to_num(calibration.at("liveMainContext")));
    let main_context_source = if c_main_given.is_some() {
        "caller"
    } else if calibration.t("liveMainModel") {
        "assumed-latest-claude-log"
    } else {
        "assumed-default"
    };

    let candidate: Value = if options.t("subModel") {
        let sub_model = js_string(options.at("subModel"));
        let peer = infer_provider_peer(&sub_model, "");
        json!({
            "model": options.at("subModel"),
            "provider": if options.t("subProvider") { options.at("subProvider").clone() } else { json!(peer) },
            "peer": peer,
        })
    } else if options.at("routing").t("recommended") {
        options.at("routing").at("recommended").clone()
    } else {
        json!({ "model": "claude-haiku", "provider": "anthropic", "peer": "claude" })
    };
    let candidate_model = js_string_or_empty(candidate.at("model"));

    let is_warm_prefix = match options.at("isWarmPrefix") {
        Value::Bool(b) => *b,
        _ => calibration.arr("warmModels").contains(candidate.at("model")),
    };

    let mut cost_input = Map::new();
    cost_input.insert("cMain".into(), num(c_main));
    cost_input.insert("rAfter".into(), workload.at("rAfter").clone());
    cost_input.insert("estDirtyTokens".into(), workload.at("estDirtyTokens").clone());
    cost_input.insert("estTurns".into(), workload.at("estTurns").clone());
    cost_input.insert("parentModel".into(), json!(parent_model));
    cost_input.insert("parentProvider".into(), json!(parent_provider));
    if let Some(model) = candidate.get("model") {
        cost_input.insert("subModel".into(), model.clone());
    }
    if let Some(provider) = candidate.get("provider") {
        cost_input.insert("subProvider".into(), provider.clone());
    }
    cost_input.insert("isWarmPrefix".into(), json!(is_warm_prefix));
    cost_input.insert("hasFullTools".into(), workload.at("hasFullTools").clone());
    cost_input.insert("calibration".into(), calibration.clone());
    let calc = compute_v4_dispatch_costs(&Value::Object(cost_input));

    // Without evidence about the main context, the cost comparison rests on an assumed number:
    // keep a spawn recommendation only when the task is clearly heavy on its own.
    let clearly_heavy = workload.t("heavyIoSignal")
        || options.s("difficulty") == "complex"
        || workload.n("estDirtyTokens") >= HEAVY_DIRTY_TOKENS
        || workload.n("estTurns") >= HEAVY_TURNS;
    let cost_says_sub = calc.t("recommendSub");
    let assumed = c_main_given.is_none();
    let recommend_sub = cost_says_sub && (!assumed || clearly_heavy);

    let sub_factor = calc.n("subFactor");
    let action = if !recommend_sub {
        "solo"
    } else if sub_factor == 0.0 {
        "spawn_local"
    } else if sub_factor <= 0.25 {
        "spawn_fast"
    } else if sub_factor < 1.0 {
        "spawn_balanced"
    } else {
        "spawn_flagship"
    };

    let main_k = num(js_round(c_main / 1000.0));
    let (savings, solo_k, sub_k) = (calc.at("savingsPct"), calc.at("soloCostK"), calc.at("subCostK"));
    let assumed_from = if main_context_source == "assumed-default" {
        "默认值"
    } else {
        "本机最近一次 Claude 会话日志，未必是当前会话"
    };
    let reason = if cost_says_sub && !recommend_sub {
        format!(
            "未提供主控上下文（cMain），按假定值 {main_k}k（{assumed_from}）估算拆 {candidate_model} 可省 {savings}%，依据不足且任务不重，先留在主控（Solo {solo_k}k vs Sub {sub_k}k）"
        )
    } else {
        let base = if recommend_sub {
            format!("拆 {candidate_model} 预计省 {savings}%（主控 {main_k}k，Sub {sub_k}k vs Solo {solo_k}k）")
        } else {
            format!("留在主控吃热缓存更省（主控 {main_k}k，Solo {solo_k}k vs Sub {sub_k}k）")
        };
        if assumed {
            format!("{base}；未提供 cMain，主控上下文按假定值 {main_k}k（{assumed_from}）估算")
        } else {
            base
        }
    };

    let mut out = Map::new();
    out.insert("action".into(), json!(action));
    out.insert("recommendSub".into(), json!(recommend_sub));
    if recommend_sub {
        if let Some(model) = candidate.get("model") {
            out.insert("targetModel".into(), model.clone());
        }
        if let Some(peer) = candidate.get("peer") {
            out.insert("targetPeer".into(), peer.clone());
        }
    } else {
        out.insert("targetModel".into(), parent_model_value.clone());
        out.insert("targetPeer".into(), json!(parent_provider));
    }
    out.insert("savingsPct".into(), savings.clone());
    out.insert("soloCostK".into(), solo_k.clone());
    out.insert("subCostK".into(), sub_k.clone());
    out.insert("mainContextK".into(), main_k.clone());
    out.insert("isWarmPrefix".into(), json!(is_warm_prefix));
    out.insert("workload".into(), workload);
    out.insert(
        "calibration".into(),
        json!({
            "source": calibration.at("source"),
            "sampleCount": calibration.at("sampleCount"),
            "p0Full": calibration.at("p0Full"),
            "p0Light": calibration.at("p0Light"),
            "alpha": calibration.at("alpha"),
        }),
    );
    out.insert("reason".into(), json!(reason));
    // Added by the headroom fix: where `mainContextK` came from
    // ("caller" | "assumed-default" | "assumed-latest-claude-log").
    out.insert("mainContextSource".into(), json!(main_context_source));
    Value::Object(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state() -> Value {
        json!({ "agents": [{ "role": "master", "model": "claude-fable-5-2" }] })
    }

    fn eval(mut options: Value) -> Value {
        options.set("calibration", default_calibration());
        evaluate_cache_dispatch(&state(), &options)
    }

    #[test]
    fn to_fixed_matches_js() {
        assert_eq!(to_fixed(0.125, 2), 0.13);
        assert_eq!(to_fixed(0.25, 1), 0.3);
        assert_eq!(to_fixed(1.005, 2), 1.0); // 1.005 is really 1.00499999999999989…
        assert_eq!(to_fixed(-581.94, 1), -581.9);
        assert_eq!(to_fixed(99.96, 1), 100.0);
        assert_eq!(to_fixed(0.04, 1), 0.0);
        assert_eq!(to_fixed(60.46227, 1), 60.5);
        assert_eq!(to_fixed(7.0, 0), 7.0);
    }

    #[test]
    fn price_factors_match_js() {
        assert_eq!(get_model_price_factor("gemini-2.5-flash", ""), 0.25);
        // "gemini" no longer counts as "mini": a Pro model is priced as a flagship.
        assert_eq!(get_model_price_factor("gemini-2.5-pro", ""), 1.0);
        assert_eq!(get_model_price_factor("claude-haiku", ""), 0.2);
        assert_eq!(get_model_price_factor("x", "Local"), 0.0);
        assert_eq!(get_model_price_factor("gpt-5-nano", ""), 0.1);
        assert_eq!(get_model_price_factor("claude-sonnet", ""), 0.6);
        assert_eq!(get_model_price_factor("claude-opus-4", ""), 1.0);
        assert_eq!(get_provider_pricing("gpt-5", ""), OPENAI_PRICING);
        assert_eq!(get_provider_pricing("mistral", "Mistral"), ANTHROPIC_PRICING);
        assert_eq!(get_provider_pricing("qwen", ""), LOCAL_PRICING);
    }

    #[test]
    fn workload_matches_js() {
        assert_eq!(
            estimate_task_workload(&json!({ "title": "Rename var", "steps": ["a", "b"] })),
            json!({ "estTurns": 3, "estDirtyTokens": 6000, "rAfter": 6, "hasFullTools": true, "heavyIoSignal": false })
        );
        assert_eq!(
            estimate_task_workload(&json!({ "filesCount": 40, "difficulty": "simple" })),
            json!({ "estTurns": 45, "estDirtyTokens": 150000, "rAfter": 3, "hasFullTools": true, "heavyIoSignal": false })
        );
        assert_eq!(
            estimate_task_workload(&Value::Null),
            json!({ "estTurns": 6, "estDirtyTokens": 18000, "rAfter": 3, "hasFullTools": true, "heavyIoSignal": false })
        );
    }

    #[test]
    fn cost_model_matches_js() {
        let calc = compute_v4_dispatch_costs(&json!({
            "cMain": 33333, "rAfter": 7, "estDirtyTokens": 12345, "estTurns": 9,
            "subModel": "gpt-5-mini", "subProvider": "openai", "isWarmPrefix": true
        }));
        assert!((calc.n("soloCost") - 60462.270000000004).abs() < 1e-6);
        assert!((calc.n("subCost") - 31509.059999999998).abs() < 1e-6);
        assert_eq!(calc.at("soloCostK"), &json!(60.5));
        assert_eq!(calc.at("subCostK"), &json!(31.5));
        assert_eq!(calc.at("savingsPct"), &json!(47.9));
        assert_eq!(calc.at("recommendSub"), &json!(true));
        assert_eq!(calc.at("subFactor"), &json!(0.2));
        assert_eq!(calc.at("parentFactor"), &json!(1));
    }

    /// Checks the fields the JS returned for the same input (expected values come from running
    /// `server/cache-dispatch.mjs` with `DEFAULT_CALIBRATION`).
    fn assert_js(r: &Value, action: &str, model: &str, peer: &str, savings: f64, solo: f64, sub: f64, main_k: i64, reason: &str) {
        assert_eq!(r.s("action"), action);
        assert_eq!(r.at("recommendSub"), &json!(action != "solo"));
        assert_eq!(r.s("targetModel"), model);
        assert_eq!(r.s("targetPeer"), peer);
        assert_eq!(r.at("savingsPct"), &num(savings));
        assert_eq!(r.at("soloCostK"), &num(solo));
        assert_eq!(r.at("subCostK"), &num(sub));
        assert_eq!(r.at("mainContextK"), &json!(main_k));
        assert_eq!(r.s("reason"), reason);
        assert_eq!(r.s("mainContextSource"), "caller");
    }

    #[test]
    fn evaluate_matches_js_when_cmain_is_given() {
        // e2e test 16a.
        let r = eval(json!({
            "title": "Fix typo in README", "steps": [{ "title": "Edit typo" }], "cMain": 20000,
            "estTurns": 2, "estDirtyTokens": 4000, "rAfter": 1, "parentModel": "claude-opus-4",
            "subModel": "claude-opus-4", "isWarmPrefix": false
        }));
        assert_js(&r, "solo", "claude-opus-4", "claude", -581.9, 11.2, 76.7, 20,
            "留在主控吃热缓存更省（主控 20k，Solo 11.2k vs Sub 76.7k）");
        assert_eq!(
            r.at("workload"),
            &json!({ "estTurns": 2, "estDirtyTokens": 4000, "rAfter": 1, "hasFullTools": true, "heavyIoSignal": false })
        );
        let keys: Vec<&str> = r.as_object().map(|m| m.keys().map(String::as_str).collect()).unwrap_or_default();
        assert_eq!(
            keys,
            ["action", "recommendSub", "targetModel", "targetPeer", "savingsPct", "soloCostK", "subCostK",
             "mainContextK", "isWarmPrefix", "workload", "calibration", "reason", "mainContextSource"]
        );
        assert_eq!(
            r.at("calibration"),
            &json!({ "source": "default", "sampleCount": 0, "p0Full": 49500, "p0Light": 4200, "alpha": 0.62 })
        );

        // e2e test 16b.
        let r = eval(json!({
            "title": "Run full E2E regression and grep logs",
            "steps": [{ "title": "Scan failure logs" }, { "title": "Run full test suite" }, { "title": "Summarize root cause" }],
            "difficulty": "simple", "cMain": 120000, "parentModel": "claude-opus-4",
            "subModel": "claude-haiku-4", "isWarmPrefix": true
        }));
        assert_js(&r, "spawn_fast", "claude-haiku-4", "claude", 87.2, 384.3, 49.3, 120,
            "拆 claude-haiku-4 预计省 87.2%（主控 120k，Sub 49.3k vs Solo 384.3k）");
        assert!(r.n("savingsPct") > 50.0);

        // The observed live case, with the main context size stated by the caller: unchanged.
        let r = eval(json!({
            "title": "查看项目结构", "steps": ["读取 util", "读取 store", "读取 JS 源", "汇总"],
            "difficulty": "medium", "cMain": 80000, "subModel": "gemini-2.5-flash",
            "subProvider": "Google Antigravity (实返)"
        }));
        assert_js(&r, "spawn_fast", "gemini-2.5-flash", "gemini", 63.1, 248.9, 92.0, 80,
            "拆 gemini-2.5-flash 预计省 63.1%（主控 80k，Sub 92k vs Solo 248.9k）");

        let steps: Vec<Value> = (1..=6).map(|i| json!({ "title": format!("step {i}") })).collect();
        let r = eval(json!({
            "title": "Implement feature", "steps": steps, "difficulty": "complex", "cMain": 150000,
            "subModel": "gpt-6.2-sol", "filesCount": 9
        }));
        assert_js(&r, "solo", "claude-fable-5-2", "claude", -3.3, 849.5, 877.6, 150,
            "留在主控吃热缓存更省（主控 150k，Solo 849.5k vs Sub 877.6k）");

        let r = eval(json!({
            "title": "x", "difficulty": "simple", "cMain": 5000, "subModel": "qwen",
            "subProvider": "Local", "hasFullTools": false
        }));
        assert_js(&r, "spawn_local", "qwen", "local", 96.2, 23.6, 0.9, 5,
            "拆 qwen 预计省 96.2%（主控 5k，Sub 0.9k vs Solo 23.6k）");

        let r = eval(json!({
            "title": "refine", "steps": [{ "title": "a" }, { "title": "b" }], "cMain": 64000,
            "subModel": "gemini-2.5-flash-lite", "isWarmPrefix": true, "hasFullTools": false
        }));
        assert_js(&r, "spawn_fast", "gemini-2.5-flash-lite", "gemini", 93.4, 89.5, 5.9, 64,
            "拆 gemini-2.5-flash-lite 预计省 93.4%（主控 64k，Sub 5.9k vs Solo 89.5k）");

        let r = eval(json!({
            "title": "plan", "cMain": 45000, "parentModel": "gpt-6.2-sol",
            "subModel": "claude-sonnet-5-5", "isWarmPrefix": true
        }));
        assert_js(&r, "spawn_balanced", "claude-sonnet-5-5", "claude", 54.4, 104.6, 47.7, 45,
            "拆 claude-sonnet-5-5 预计省 54.4%（主控 45k，Sub 47.7k vs Solo 104.6k）");
    }

    #[test]
    fn no_cmain_and_small_task_leans_solo() {
        // The observed case: four file-reading steps, no cMain, calibration says the last Claude
        // session on the machine sat at 80k.
        let mut calibration = default_calibration();
        calibration.set("liveMainContext", 80_000);
        calibration.set("liveMainModel", "claude-fable-5-2");
        let options = json!({
            "title": "查看项目结构", "steps": ["读取 util", "读取 store", "读取 JS 源", "汇总"],
            "difficulty": "medium",
            "routing": { "recommended": { "model": "gemini-2.5-flash", "provider": "Google Antigravity (实返)", "peer": "gemini" } },
            "calibration": calibration
        });
        let r = evaluate_cache_dispatch(&state(), &options);
        assert_eq!(r.s("action"), "solo");
        assert_eq!(r.at("recommendSub"), &json!(false));
        assert_eq!(r.s("targetModel"), "claude-fable-5-2");
        assert_eq!(r.s("targetPeer"), "claude");
        assert_eq!(r.at("mainContextK"), &json!(80));
        assert_eq!(r.s("mainContextSource"), "assumed-latest-claude-log");
        // The numbers of the cost model are reported unchanged.
        assert_eq!(r.at("savingsPct"), &json!(63.1));
        assert!(r.s("reason").contains("假定值 80k"), "{}", r.s("reason"));
        assert!(r.s("reason").contains("先留在主控"));

        // Same with the plain default (30k).
        let r = eval(json!({ "title": "看看代码", "steps": ["a", "b", "c", "d"], "subModel": "claude-haiku-4" }));
        assert_eq!(r.s("action"), "solo");
        assert_eq!(r.s("mainContextSource"), "assumed-default");
        assert_eq!(r.at("mainContextK"), &json!(30));
        assert!(r.s("reason").contains("假定值 30k（默认值）"), "{}", r.s("reason"));

        // A non-numeric cMain is no evidence either.
        let r = eval(json!({ "title": "看看代码", "steps": ["a", "b", "c", "d"], "subModel": "claude-haiku-4", "cMain": null }));
        assert_eq!(r.s("action"), "solo");
    }

    #[test]
    fn no_cmain_but_clearly_heavy_still_spawns_and_says_what_was_assumed() {
        let r = eval(json!({
            "title": "Run full E2E regression and grep logs",
            "steps": ["Scan failure logs", "Run full test suite", "Summarize root cause"],
            "subModel": "claude-haiku-4", "isWarmPrefix": true
        }));
        assert_eq!(r.s("action"), "spawn_fast");
        assert_eq!(r.at("recommendSub"), &json!(true));
        assert_eq!(r.s("targetModel"), "claude-haiku-4");
        assert_eq!(r.s("mainContextSource"), "assumed-default");
        assert!(r.s("reason").starts_with("拆 claude-haiku-4 预计省"));
        assert!(r.s("reason").contains("未提供 cMain，主控上下文按假定值 30k（默认值）估算"));

        // Many files to touch is heavy too.
        let r = eval(json!({ "title": "apply change", "filesCount": 20, "subModel": "claude-haiku-4", "isWarmPrefix": true }));
        assert_eq!(r.s("action"), "spawn_fast");

        // When the cost model itself says solo, nothing changes apart from the note.
        let r = eval(json!({ "title": "Fix typo", "subModel": "claude-opus-4" }));
        assert_eq!(r.s("action"), "solo");
        assert!(r.s("reason").starts_with("留在主控吃热缓存更省"));
        assert!(r.at("savingsPct").as_f64().unwrap_or(0.0) < 0.0);
    }

    #[test]
    fn odd_input_never_panics() {
        for options in [Value::Null, json!([]), json!("x"), json!({ "steps": "no", "title": 5, "cMain": "big", "routing": 3 })] {
            let mut o = options.clone();
            if o.is_object() {
                o.set("calibration", default_calibration());
                let r = evaluate_cache_dispatch(&Value::Null, &o);
                assert!(r.at("action").is_string());
            }
            let _ = estimate_task_workload(&options);
            let _ = compute_v4_dispatch_costs(&options);
        }
    }

    const MAIN_LOG: &str = r#"{"uuid":"u1","timestamp":"2026-12-12T06:50:00.000Z","message":{"id":"m1","role":"assistant","model":"claude-fable-5-2","usage":{"input_tokens":10,"cache_creation_input_tokens":40000,"cache_read_input_tokens":0,"output_tokens":300}}}
{"uuid":"u2","timestamp":"2026-12-12T06:59:00.000Z","message":{"id":"m2","role":"assistant","model":"claude-fable-5-2","usage":{"input_tokens":20,"cache_creation_input_tokens":2500,"cache_read_input_tokens":61000,"output_tokens":900}}}
{"uuid":"u3","timestamp":"2026-12-12T06:59:30.000Z","message":{"id":"m2","role":"assistant","model":"claude-fable-5-2","usage":{"input_tokens":20,"cache_creation_input_tokens":2500,"cache_read_input_tokens":61000,"output_tokens":900}}}
{"type":"user","message":{"role":"user","content":"mentions \"usage\" only"}}
not json "usage"
"#;
    const SUB_WARM: &str = r#"{"uuid":"a1","timestamp":"2026-12-12T06:40:00.000Z","message":{"id":"s1","role":"assistant","model":"claude-haiku-5","usage":{"input_tokens":5,"cache_creation_input_tokens":9000,"cache_read_input_tokens":42000,"output_tokens":120}}}
{"uuid":"a2","timestamp":"2026-12-12T06:41:00.000Z","message":{"id":"s2","role":"assistant","model":"claude-haiku-5","usage":{"input_tokens":7,"cache_creation_input_tokens":6000,"cache_read_input_tokens":51000,"output_tokens":200}}}
{"uuid":"a3","timestamp":"2026-12-12T06:42:00.000Z","message":{"id":"s3","role":"assistant","model":"claude-haiku-5","usage":{"input_tokens":9,"cache_creation_input_tokens":8000,"cache_read_input_tokens":57000,"output_tokens":815}}}
"#;
    const SUB_COLD: &str = r#"{"uuid":"b1","timestamp":"2026-12-12T06:58:00.000Z","message":{"id":"c1","role":"assistant","model":"claude-sonnet-5-5","usage":{"input_tokens":3,"cache_creation_input_tokens":48000,"cache_read_input_tokens":0,"output_tokens":90}}}
{"uuid":"b2","timestamp":"2026-12-12T06:58:30.000Z","message":{"id":"c2","role":"assistant","model":"claude-sonnet-5-5","usage":{"input_tokens":4,"cache_creation_input_tokens":20000,"cache_read_input_tokens":48003,"output_tokens":1111}}}
"#;
    const SUB_LIGHT: &str = r#"{"uuid":"d1","timestamp":"2026-12-12T05:00:00.000Z","message":{"id":"l1","role":"assistant","model":"claude-haiku-5","usage":{"input_tokens":2,"cache_creation_input_tokens":3000,"cache_read_input_tokens":0,"output_tokens":55}}}
"#;

    #[test]
    fn calibration_matches_js_and_reuses_unchanged_files() {
        let root = std::env::temp_dir().join(format!("vp-cal-{}-{}", std::process::id(), now_ms()));
        let sub_dir = root.join("proj").join("sess").join("subagents");
        std::fs::create_dir_all(&sub_dir).expect("temp dir");
        std::fs::write(root.join("proj").join("sess.jsonl"), MAIN_LOG).expect("write");
        std::fs::write(sub_dir.join("agent-warm.jsonl"), SUB_WARM).expect("write");
        std::fs::write(sub_dir.join("agent-cold.jsonl"), SUB_COLD).expect("write");
        std::fs::write(sub_dir.join("agent-light.jsonl"), SUB_LIGHT).expect("write");
        std::fs::write(sub_dir.join("ignored.txt"), SUB_WARM).expect("write");

        let now = parse_iso_ms("2026-12-12T07:01:00.000Z").unwrap_or(0);
        let options = json!({ "claudeDir": root.to_string_lossy(), "nowMs": now });
        let profile = calibrate_cache_profile(&options);
        let mut warm: Vec<&str> = profile.arr("warmModels").iter().filter_map(Value::as_str).collect();
        warm.sort();
        assert_eq!(warm, ["claude-fable-5-2", "claude-sonnet-5-5"]);
        let mut expected = json!({
            "p0Full": 49504, "p0Light": 3002, "warmTurn1Cost": 15456, "coldTurn1Cost": 60004,
            "alpha": 0.49, "summaryShort": 815, "summaryLong": 1450,
            "liveMainContext": 63520, "liveMainModel": "claude-fable-5-2",
            "sampleCount": 3, "source": "local-calibrated"
        });
        let mut got = profile.clone();
        got.del("warmModels");
        assert_eq!(got, expected);

        // Second look: same answer straight from the per-file summaries.
        let cached_before = {
            let cache = calibration_cache().lock().unwrap_or_else(|e| e.into_inner());
            cache.files.keys().filter(|p| p.starts_with(&root)).count()
        };
        assert_eq!(cached_before, 4);
        assert_eq!(calibrate_cache_profile(&options), profile);

        // A grown log is re-read; a deleted one is forgotten.
        let grown = format!(
            "{MAIN_LOG}{}\n",
            r#"{"uuid":"u9","timestamp":"2026-12-12T07:00:30.000Z","message":{"id":"m9","role":"assistant","model":"claude-opus-5-5","usage":{"input_tokens":1,"cache_creation_input_tokens":999,"cache_read_input_tokens":70000,"output_tokens":5}}}"#
        );
        std::fs::write(root.join("proj").join("sess.jsonl"), grown).expect("write");
        std::fs::remove_file(sub_dir.join("agent-light.jsonl")).expect("remove");
        let profile = calibrate_cache_profile(&options);
        expected.set("liveMainContext", 71000);
        expected.set("liveMainModel", "claude-opus-5-5");
        expected.set("p0Light", 4200);
        expected.set("sampleCount", 2);
        expected.set("summaryShort", 963);
        let mut got = profile.clone();
        got.del("warmModels");
        assert_eq!(got, expected);
        {
            let cache = calibration_cache().lock().unwrap_or_else(|e| e.into_inner());
            assert_eq!(cache.files.keys().filter(|p| p.starts_with(&root)).count(), 3);
        }

        // An empty directory gives the defaults.
        let empty = root.join("empty");
        std::fs::create_dir_all(&empty).expect("temp dir");
        assert_eq!(calibrate_cache_profile(&json!({ "claudeDir": empty.to_string_lossy() })), default_calibration());
        let _ = std::fs::remove_dir_all(&root);
    }
}
