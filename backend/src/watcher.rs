//! 0-token task progress watcher (port of `server/task-watcher.mjs`).
//!
//! A running task may carry `watch: { pid, logPath, total, pattern }`. Polling counts finished
//! units in the tail of the log, derives progress and an ETA, and notices when the background
//! process exits. No model is involved.

use crate::store::Store;
use crate::util::{self, num, to_num, truthy, V};
use regex::Regex;
use serde_json::{json, Map, Value};
use std::io::{Read, Seek, SeekFrom};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

const MAX_LOG_TAIL_BYTES: u64 = 1024 * 1024;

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
    } else if x.fract() == 0.0 && x.abs() < 1.0e15 {
        format!("{}", x as i64)
    } else {
        format!("{x}")
    }
}

/// JS `String.prototype.trim` (also strips U+FEFF, does not strip U+0085).
fn js_trim(s: &str) -> &str {
    s.trim_matches(|c: char| (c.is_whitespace() && c != '\u{85}') || c == '\u{feff}')
}

/// JS `Date.parse(a || b || ...)`: the first truthy candidate decides.
fn parse_first_date(candidates: &[&Value]) -> Option<f64> {
    let first = candidates.iter().find(|v| truthy(v))?;
    first.as_str().and_then(util::parse_iso_ms).map(|ms| ms as f64)
}

pub fn format_short_duration(ms: f64) -> String {
    let total_sec = js_round(ms / 1000.0).max(0.0);
    let total_sec = if total_sec.is_nan() { 0 } else { total_sec.min(9.0e15) as i64 };
    if total_sec < 60 {
        return format!("{total_sec}s");
    }
    let total_min = total_sec / 60;
    if total_min < 60 {
        return format!("{total_min}m");
    }
    let hours = total_min / 60;
    let mins = total_min % 60;
    if mins > 0 {
        format!("{hours}h{mins}m")
    } else {
        format!("{hours}h")
    }
}

pub fn normalize_task_duration_key(title: &str) -> String {
    js_trim(title).to_lowercase()
}

/// `String(title || '')` for a task title.
fn title_string(title: &Value) -> String {
    match title {
        Value::String(s) => s.clone(),
        v if truthy(v) => v.to_string(),
        _ => String::new(),
    }
}

/// Records how long `task` took into `state.taskDurations`.
pub fn record_task_duration(state: &mut Value, task: &Value, now_ms: i64) {
    if !state.is_object() || !task.t("title") {
        return;
    }
    let Some(started_ms) = parse_first_date(&[task.at("startedAt"), task.at("createdAt")]) else {
        return;
    };
    let elapsed_ms = now_ms as f64 - started_ms;
    if !(1000.0..=12.0 * 3_600_000.0).contains(&elapsed_ms) {
        return;
    }

    let durations = state.obj_mut("taskDurations");
    let key = normalize_task_duration_key(&title_string(task.at("title")));
    if key.is_empty() {
        return;
    }
    let prev = durations.get(&key).and_then(|prev| {
        Some((prev.at("avgMs").as_f64()?, prev.at("samples").as_f64()?))
    });
    let entry = match prev {
        Some((avg_ms, prev_samples)) => {
            let samples = prev_samples + 1.0;
            json!({
                "avgMs": num(js_round((avg_ms * prev_samples + elapsed_ms) / samples)),
                "lastMs": num(elapsed_ms),
                "samples": num(samples),
            })
        }
        None => json!({ "avgMs": num(elapsed_ms), "lastMs": num(elapsed_ms), "samples": 1 }),
    };
    durations.insert(key, entry);
}

/// `process.kill(pid, 0)` without libc: `kill -0 <pid>`. A process that exists but belongs to
/// someone else (EPERM) counts as alive.
pub fn is_pid_alive(pid: i64) -> bool {
    if pid <= 1 {
        return false;
    }
    for program in ["/bin/kill", "kill"] {
        let output = Command::new(program)
            .arg("-0")
            .arg(pid.to_string())
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .output();
        if let Ok(output) = output {
            if output.status.success() {
                return true;
            }
            let stderr = String::from_utf8_lossy(&output.stderr).to_lowercase();
            return stderr.contains("not permitted");
        }
    }
    // No usable `kill`: `ps -p` exits 0 for any existing process, whoever owns it.
    Command::new("ps")
        .arg("-p")
        .arg(pid.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

fn default_unit_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?mR)^\s*(?:PASS|FAIL|✔|✖|ok\s+[0-9]+|not ok\s+[0-9]+)\s+").expect("static regex")
    })
}

/// Last `MAX_LOG_TAIL_BYTES` of a log; `None` when it is missing, empty or unreadable.
fn read_log_tail(log_path: &str) -> Option<String> {
    let mut file = std::fs::File::open(log_path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() == 0 {
        return None;
    }
    let read_size = meta.len().min(MAX_LOG_TAIL_BYTES);
    file.seek(SeekFrom::Start(meta.len() - read_size)).ok()?;
    let mut buf = Vec::with_capacity(read_size as usize);
    file.take(read_size).read_to_end(&mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf).into_owned())
}

/// Number of finished units (`PASS x`, `ok 3`, ... or matches of `custom_pattern`, compiled
/// multi-line) in the last 1 MiB of the log. `0` for anything unreadable or an invalid pattern.
pub fn count_completed_units_in_log(log_path: &str, custom_pattern: Option<&str>) -> Value {
    if log_path.is_empty() {
        return Value::from(0);
    }
    let Some(text) = read_log_tail(log_path) else { return Value::from(0) };
    let count = match custom_pattern.filter(|p| !p.is_empty()) {
        Some(pattern) => match Regex::new(&format!("(?mR){pattern}")) {
            Ok(re) => re.find_iter(&text).count(),
            Err(_) => 0,
        },
        None => default_unit_regex().find_iter(&text).count(),
    };
    Value::from(count as u64)
}

/// The fields whose change makes a poll worth broadcasting (`JSON.stringify` of the subset).
fn watch_snapshot(task: &Value) -> String {
    let mut snap = Map::new();
    for key in ["progress", "outputSummary", "liveUnits", "liveEtaSeconds", "watchState"] {
        if let Some(v) = task.get(key) {
            snap.insert(key.to_string(), v.clone());
        }
    }
    Value::Object(snap).to_string()
}

/// `now_ms = None` means "now".
pub fn poll_task_watchers(store: &mut Store, now_ms: Option<i64>) -> Value {
    let now_ms = now_ms.unwrap_or_else(util::now_ms) as f64;
    let running: Vec<usize> = store
        .state
        .arr("tasks")
        .iter()
        .enumerate()
        .filter(|(_, t)| t.s("status") == "running")
        .map(|(i, _)| i)
        .collect();
    if running.is_empty() {
        return json!({ "changed": false });
    }

    let mut changed = false;

    for index in running {
        let Some(mut task) = store.state.arr("tasks").get(index).cloned() else { continue };
        let before = watch_snapshot(&task);

        let started_ms =
            parse_first_date(&[task.at("startedAt"), task.at("updatedAt"), task.at("createdAt")])
                .filter(|ms| *ms != 0.0)
                .unwrap_or(now_ms);
        let elapsed_ms = (now_ms - started_ms).max(0.0);
        let watch = task.at("watch").clone();

        if watch.t("logPath") && to_num(watch.at("total")) > 0.0 {
            let total = to_num(watch.at("total"));
            let counted = count_completed_units_in_log(watch.s("logPath"), watch.opt_s("pattern"));
            let done = total.min(to_num(&counted));
            if done > 0.0 {
                let pct = js_round((done / total) * 100.0).clamp(5.0, 99.0);
                let eta_ms =
                    if done < total { js_round((elapsed_ms / done) * (total - done)) } else { 0.0 };
                let progress = task.n("progress").max(pct);
                task.set("progress", num(progress));
                task.set("liveUnits", json!({ "done": num(done), "total": num(total) }));
                task.set("liveEtaSeconds", num(js_round(eta_ms / 1000.0)));
                let eta_label = if eta_ms > 0.0 {
                    format!("{}{}", crate::util::tr("预计余 ", "about "), format_short_duration(eta_ms)) + crate::util::tr("", " left")
                } else {
                    crate::util::tr("即将完成", "Almost done").to_string()
                };
                task.set(
                    "outputSummary",
                    format!("{}/{} · {}", fmt_num(done), fmt_num(total), eta_label),
                );
            }
        }

        let mut notification: Option<Value> = None;
        if watch.t("pid") {
            let pid = to_num(watch.at("pid"));
            let alive = pid.is_finite() && pid.fract() == 0.0 && is_pid_alive(pid as i64);
            if alive {
                task.set("watchState", "alive");
            } else if task.s("watchState") != "exited" {
                task.set("watchState", "exited");
                task.set("liveEtaSeconds", 0);
                let summary =
                    if crate::util::is_en() {
                        format!("Background process ended (took {}), awaiting summary", format_short_duration(elapsed_ms))
                    } else {
                        format!("后台进程已结束（耗时 {}），待汇总", format_short_duration(elapsed_ms))
                    };
                task.set("outputSummary", summary.clone());
                let title = match task.get("title") {
                    Some(Value::String(s)) => s.clone(),
                    Some(other) => other.to_string(),
                    None => "undefined".to_string(),
                };
                let mut notif = Map::new();
                for (key, source) in
                    [("trackId", "trackId"), ("taskId", "id"), ("agentId", "assignedAgentId")]
                {
                    if let Some(v) = task.get(source) {
                        notif.insert(key.to_string(), v.clone());
                    }
                }
                notif.insert("kind".into(), Value::from("task_done"));
                notif.insert("title".into(), Value::from(if crate::util::is_en() { format!("{title}: background process ended") } else { format!("{title} 后台进程已结束") }));
                notif.insert("message".into(), Value::from(summary));
                notification = Some(Value::Object(notif));
            }
        }

        if !task.t("liveUnits") && task.s("watchState") != "exited" {
            let key = normalize_task_duration_key(&title_string(task.at("title")));
            let avg_ms = to_num(store.state.at("taskDurations").at(&key).at("avgMs"));
            if store.state.at("taskDurations").at(&key).t("avgMs") && avg_ms > 0.0 {
                let rem_ms = (avg_ms - elapsed_ms).max(0.0);
                task.set("liveEtaSeconds", num(js_round(rem_ms / 1000.0)));
            }
        }

        if before != watch_snapshot(&task) {
            changed = true;
        }
        if let Some(slot) = store.state.arr_mut("tasks").get_mut(index) {
            *slot = task;
        }
        if let Some(notification) = notification {
            store.push_notification(notification);
        }
    }

    if changed {
        store.broadcast_state();
    }

    json!({ "changed": changed })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::iso_from_ms;
    use std::path::PathBuf;

    /// A fixture file under the system temp dir, removed on drop.
    struct TempLog(PathBuf);

    impl TempLog {
        fn new(tag: &str, body: &str) -> TempLog {
            let path = std::env::temp_dir().join(format!("{}.log", util::uid(&format!("edgedock-watch-{tag}"))));
            std::fs::write(&path, body).expect("write fixture log");
            TempLog(path)
        }
        fn path(&self) -> String {
            self.0.to_string_lossy().to_string()
        }
    }

    impl Drop for TempLog {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    #[test]
    fn watcher_formats_durations_and_keys() {
        assert_eq!(format_short_duration(-5.0), "0s");
        assert_eq!(format_short_duration(59_400.0), "59s");
        assert_eq!(format_short_duration(59_500.0), "1m");
        assert_eq!(format_short_duration(30.0 * 60_000.0), "30m");
        assert_eq!(format_short_duration(3_600_000.0), "1h");
        assert_eq!(format_short_duration(3_600_000.0 + 5.0 * 60_000.0), "1h5m");
        assert_eq!(normalize_task_duration_key("  Run Integration Suite \n"), "run integration suite");
    }

    #[test]
    fn watcher_counts_units_in_log() {
        let log = TempLog::new(
            "units",
            "PASS test-1.spec.ts\nPASS test-2.spec.ts\nPASS test-3.spec.ts\nFAIL test-4.spec.ts",
        );
        assert_eq!(count_completed_units_in_log(&log.path(), None), json!(4));
        assert_eq!(count_completed_units_in_log(&log.path(), Some("^FAIL ")), json!(1));
        assert_eq!(count_completed_units_in_log(&log.path(), Some("test-\\d")), json!(4));
        assert_eq!(count_completed_units_in_log(&log.path(), Some("(unclosed")), json!(0));
        assert_eq!(count_completed_units_in_log("", None), json!(0));
        assert_eq!(count_completed_units_in_log("/nonexistent/edgedock.log", None), json!(0));

        let tap = TempLog::new("tap", "ok 1 - a\r\nnot ok 2 - b\r\n  ✔ c\n✖ d\nok done\nPASSED\n");
        assert_eq!(count_completed_units_in_log(&tap.path(), None), json!(4));
        let empty = TempLog::new("empty", "");
        assert_eq!(count_completed_units_in_log(&empty.path(), None), json!(0));
    }

    #[test]
    fn watcher_only_reads_the_log_tail() {
        // One early unit, then more than 1 MiB of noise, then three units.
        let mut body = String::from("PASS early\n");
        body.push_str(&"noise line without units\n".repeat(50_000));
        body.push_str("PASS a\nPASS b\nFAIL c\n");
        let log = TempLog::new("tail", &body);
        assert_eq!(count_completed_units_in_log(&log.path(), None), json!(3));
    }

    #[test]
    fn watcher_detects_pid_state() {
        assert!(is_pid_alive(std::process::id() as i64));
        assert!(!is_pid_alive(999_999));
        assert!(!is_pid_alive(1));
        assert!(!is_pid_alive(0));
        assert!(!is_pid_alive(-4));
    }

    /// Mirrors e2e test 13.
    #[test]
    fn watcher_poll_parses_units_detects_exit_and_records_duration() {
        let log = TempLog::new(
            "poll",
            "PASS test-1.spec.ts\nPASS test-2.spec.ts\nPASS test-3.spec.ts\nFAIL test-4.spec.ts",
        );
        let now_ms = util::now_ms();
        let mut state = crate::store::create_seed_state();
        state.arr_mut("tasks").push(json!({
            "id": "task-1",
            "trackId": "track-1",
            "assignedAgentId": "agent-master",
            "title": "Run Integration Suite",
            "status": "running",
            "progress": 15,
            "startedAt": iso_from_ms(now_ms - 20_000),
            "watch": { "pid": 999_999, "logPath": log.path(), "total": 10 }
        }));
        state.arr_mut("tasks").push(json!({ "id": "task-2", "title": "Idle", "status": "pending" }));
        let mut store = Store::in_memory(state);
        let events = store.subscribe();

        let res = poll_task_watchers(&mut store, Some(now_ms));
        assert_eq!(res, json!({ "changed": true }));
        let task = store.state.arr("tasks")[0].clone();
        assert_eq!(task.at("progress"), &json!(40));
        assert_eq!(task.at("liveUnits"), &json!({ "done": 4, "total": 10 }));
        assert_eq!(task.s("watchState"), "exited");
        assert_eq!(task.at("liveEtaSeconds"), &json!(0));
        assert_eq!(task.s("outputSummary"), "后台进程已结束（耗时 20s），待汇总");

        let notif = store.state.arr("notifications")[0].clone();
        assert_eq!(notif.s("kind"), "task_done");
        assert_eq!(notif.s("title"), "Run Integration Suite 后台进程已结束");
        assert_eq!(notif.s("message"), "后台进程已结束（耗时 20s），待汇总");
        assert_eq!(notif.s("trackId"), "track-1");
        assert_eq!(notif.s("taskId"), "task-1");
        assert_eq!(notif.s("agentId"), "agent-master");
        let frames: Vec<String> = events.try_iter().map(|f| f.to_string()).collect();
        assert_eq!(frames.len(), 2, "one toast and one state broadcast");
        assert!(frames[0].starts_with("event: toast\n") && frames[1].starts_with("event: state\n"));

        // Already exited: no second notification. As in the Node version, the log counter
        // rewrites the summary on the next poll (one more change), then everything is stable.
        let again = poll_task_watchers(&mut store, Some(now_ms));
        assert_eq!(again, json!({ "changed": true }));
        assert_eq!(store.state.arr("tasks")[0].s("outputSummary"), "4/10 · 预计余 30s");
        assert_eq!(store.state.arr("tasks")[0].s("watchState"), "exited");
        assert_eq!(store.state.arr("notifications").len(), 1);
        assert_eq!(events.try_iter().count(), 1, "state only, no toast");
        let settled = poll_task_watchers(&mut store, Some(now_ms));
        assert_eq!(settled, json!({ "changed": false }));
        assert_eq!(store.state.arr("notifications").len(), 1);
        assert_eq!(events.try_iter().count(), 0);

        // Duration history, as recorded when the task is marked done.
        let mut state = store.state.clone();
        record_task_duration(&mut state, &task, now_ms);
        assert_eq!(
            state.at("taskDurations").at("run integration suite"),
            &json!({ "avgMs": 20_000, "lastMs": 20_000, "samples": 1 })
        );
        record_task_duration(&mut state, &task, now_ms + 10_001);
        assert_eq!(
            state.at("taskDurations").at("run integration suite"),
            &json!({ "avgMs": 25_001, "lastMs": 30_001, "samples": 2 })
        );
        // Too short, too long, untitled or undated tasks are not recorded.
        let mut untouched = json!({});
        record_task_duration(&mut untouched, &task, now_ms - 19_500);
        record_task_duration(&mut untouched, &task, now_ms + 13 * 3_600_000);
        record_task_duration(&mut untouched, &json!({ "startedAt": iso_from_ms(now_ms - 5_000) }), now_ms);
        record_task_duration(&mut untouched, &json!({ "title": "x", "startedAt": "garbage" }), now_ms);
        assert_eq!(untouched, json!({}));
    }

    #[test]
    fn watcher_poll_live_progress_and_history_eta() {
        let log = TempLog::new("live", "ok 1 - a\nok 2 - b\n");
        let now_ms = util::now_ms();
        let me = std::process::id();
        let mut state = crate::store::create_seed_state();
        state.set("taskDurations", json!({ "build docs": { "avgMs": 90_000, "lastMs": 90_000, "samples": 3 } }));
        state.arr_mut("tasks").push(json!({
            "id": "task-live", "title": "Unit run", "status": "running", "progress": 80,
            "startedAt": iso_from_ms(now_ms - 60_000),
            "watch": { "pid": me, "logPath": log.path(), "total": 8 }
        }));
        state.arr_mut("tasks").push(json!({
            "id": "task-hist", "title": " Build Docs ", "status": "running",
            "createdAt": iso_from_ms(now_ms - 30_000)
        }));
        let mut store = Store::in_memory(state);

        let res = poll_task_watchers(&mut store, Some(now_ms));
        assert_eq!(res, json!({ "changed": true }));
        let live = &store.state.arr("tasks")[0];
        assert_eq!(live.at("progress"), &json!(80), "progress never moves backwards");
        assert_eq!(live.at("liveUnits"), &json!({ "done": 2, "total": 8 }));
        assert_eq!(live.at("liveEtaSeconds"), &json!(180));
        assert_eq!(live.s("outputSummary"), "2/8 · 预计余 3m");
        assert_eq!(live.s("watchState"), "alive");
        let hist = &store.state.arr("tasks")[1];
        assert_eq!(hist.at("liveEtaSeconds"), &json!(60));
        assert!(hist.get("watchState").is_none());
        assert!(store.state.arr("notifications").is_empty());

        // No running task at all.
        let mut idle = Store::in_memory(crate::store::create_seed_state());
        assert_eq!(poll_task_watchers(&mut idle, None), json!({ "changed": false }));
    }
}
