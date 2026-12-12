//! 0-token task progress watcher (port of `server/task-watcher.mjs`).
#![allow(unused_variables)]
use crate::store::Store;
use serde_json::Value;

pub fn format_short_duration(ms: f64) -> String { todo!() }
pub fn normalize_task_duration_key(title: &str) -> String { todo!() }
/// Records how long `task` took into `state.taskDurations`.
pub fn record_task_duration(state: &mut Value, task: &Value, now_ms: i64) { todo!() }
pub fn is_pid_alive(pid: i64) -> bool { todo!() }
pub fn count_completed_units_in_log(log_path: &str, custom_pattern: Option<&str>) -> Value { todo!() }
/// `now_ms = None` means "now".
pub fn poll_task_watchers(store: &mut Store, now_ms: Option<i64>) -> Value { todo!() }
