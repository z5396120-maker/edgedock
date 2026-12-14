//! Plan orchestration and the multi-main-thread state machine (port of `server/orchestrator.mjs`).
//! A JS `throw new Error(msg)` becomes `Err(msg)`; the HTTP layer answers 400 `{ "error": msg }`.
//!
//! Layout:
//! * `tracks`    — fork / restore / respond (track version state machine)
//! * `chat`      — master chat, requirements-alignment gate, feature-plan creation, LLM call
//! * `org`       — departments, comm channels, agent org, sub-agent lifecycle, settings
//! * `workspace` — init / clear, task progress, master reports, markdown export
//! * `plan`      — quick-start plans (multi-main-thread isolation, auto-synced track adoption)
#![allow(dead_code)]

mod chat;
mod org;
mod plan;
mod tracks;
mod workspace;

#[cfg(test)]
mod tests;

use crate::store::{Shared, Store};
use crate::util::{truthy, V};
use serde_json::{Map, Value};
use std::cmp::Ordering;
use std::sync::MutexGuard;

pub type R = Result<Value, String>;

#[allow(unused_imports)]
pub use chat::{answer_question, capture_provider_rate_limit_headers, chat_with_master};
pub use org::{
    create_comm_channel, create_department, delete_comm_channel, toggle_comm_channel,
    update_agent_org, update_settings, update_sub_agent_lifecycle,
};
pub use plan::{add_task_to_track, quick_start_plan};
pub use tracks::{fork_track, respond_to_track, restore_track};
pub use workspace::{
    clear_workspace, export_workspace_markdown, init_workspace, post_master_report,
    report_task_progress,
};

pub(crate) const ALLOWED_TASK_STATUSES: [&str; 4] = ["pending", "running", "blocked", "done"];
pub(crate) const ALLOWED_REPORT_KINDS: [&str; 4] = ["report", "decision", "review", "chat"];
pub(crate) const TIERS: [&str; 3] = ["flagship", "balanced", "fast"];

/// Locks the shared store, recovering from a poisoned lock instead of panicking.
pub(crate) fn lock(shared: &Shared) -> MutexGuard<'_, Store> {
    shared.lock().unwrap_or_else(|e| e.into_inner())
}

/// JS `Math.round` (halves round towards +infinity).
pub(crate) fn js_round(x: f64) -> f64 {
    (x + 0.5).floor()
}

/// `Math.max(0, Math.min(100, Math.round(x)))`.
pub(crate) fn clamp_pct(x: f64) -> f64 {
    js_round(x).min(100.0).max(0.0)
}

/// JS number-to-string for the values the board deals with.
pub(crate) fn num_str(f: f64) -> String {
    if f.is_nan() {
        "NaN".to_string()
    } else if f.is_finite() && f.fract() == 0.0 && f.abs() < 9.0e15 {
        format!("{}", f as i64)
    } else {
        format!("{f}")
    }
}

/// JS string interpolation of a value (`${value}`); `None` is `undefined`.
pub(crate) fn js_str(v: Option<&Value>) -> String {
    match v {
        None => "undefined".to_string(),
        Some(Value::Null) => "null".to_string(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Number(n)) => num_str(n.as_f64().unwrap_or(f64::NAN)),
        Some(Value::Array(items)) => items
            .iter()
            .map(|x| if x.is_null() { String::new() } else { js_str(Some(x)) })
            .collect::<Vec<_>>()
            .join(","),
        Some(Value::Object(_)) => "[object Object]".to_string(),
    }
}

/// `${obj.key}`.
pub(crate) fn tpl(obj: &Value, key: &str) -> String {
    js_str(obj.get(key))
}

/// `${obj.key || fallback}`.
pub(crate) fn or_str(obj: &Value, key: &str, fallback: &str) -> String {
    match obj.get(key) {
        Some(v) if truthy(v) => js_str(Some(v)),
        _ => fallback.to_string(),
    }
}

/// `typeof obj.key === 'string' && obj.key.trim()` — the trimmed string when non-empty.
pub(crate) fn trimmed(obj: &Value, key: &str) -> Option<String> {
    obj.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// `obj.key === id` for string ids.
pub(crate) fn id_eq(obj: &Value, key: &str, id: &str) -> bool {
    obj.get(key).and_then(Value::as_str) == Some(id)
}

/// `state.agents.find((a) => a.role === 'master') || state.agents[0]` (cloned; `null` when empty).
pub(crate) fn find_master(state: &Value) -> Value {
    let agents = state.arr("agents");
    agents
        .iter()
        .find(|a| a.s("role") == "master")
        .or_else(|| agents.first())
        .cloned()
        .unwrap_or(Value::Null)
}

/// `pickAgentForTier(state, tier).id`.
pub(crate) fn pick_agent_for_tier(state: &Value, tier: &str) -> Value {
    let agents = state.arr("agents");
    let subs: Vec<&Value> = agents.iter().filter(|a| a.s("role") == "sub").collect();
    let hit = subs
        .iter()
        .find(|a| a.s("tier") == tier && a.s("status") == "idle")
        .or_else(|| subs.iter().find(|a| a.s("tier") == tier))
        .or_else(|| subs.first())
        .copied()
        .or_else(|| agents.first());
    hit.map(|a| a.at("id").clone()).unwrap_or(Value::Null)
}

/// Indices into `state.tasks` of every task matching `keep`, sorted by `order` (stable).
pub(crate) fn sorted_task_idxs(state: &Value, keep: impl Fn(&Value) -> bool) -> Vec<usize> {
    let tasks = state.arr("tasks");
    let mut idxs: Vec<usize> = (0..tasks.len()).filter(|i| keep(&tasks[*i])).collect();
    idxs.sort_by(|a, b| {
        tasks[*a].n("order").partial_cmp(&tasks[*b].n("order")).unwrap_or(Ordering::Equal)
    });
    idxs
}

/// `state.masterMessages.slice(-2)`.
pub(crate) fn last_two_messages(state: &Value) -> Value {
    let msgs = state.arr("masterMessages");
    Value::Array(msgs[msgs.len().saturating_sub(2)..].to_vec())
}

/// Recomputes a track's status from its non-cancelled tasks (`recomputeTrackStatusFromTasks`).
pub(crate) fn recompute_track_status(state: &mut Value, track_id: &str) {
    let Some(idx) = state.arr("tracks").iter().position(|t| id_eq(t, "id", track_id)) else {
        return;
    };
    if state.arr("tracks")[idx].s("status") == "superseded" {
        return;
    }
    let statuses: Vec<&str> = state
        .arr("tasks")
        .iter()
        .filter(|t| id_eq(t, "trackId", track_id) && t.s("status") != "cancelled")
        .map(|t| t.s("status"))
        .collect();
    if statuses.is_empty() {
        return;
    }
    let next = if statuses.iter().all(|s| *s == "done") {
        "review_ready"
    } else if statuses.iter().any(|s| *s == "blocked") {
        "needs_input"
    } else if statuses.iter().any(|s| *s == "running") {
        "running"
    } else {
        "pending"
    };
    let track = &mut state.arr_mut("tracks")[idx];
    track.set("status", next);
    track.set("updatedAt", crate::util::now_iso());
}

/// Ordered object builder; `opt` skips `None` the way `JSON.stringify` drops `undefined`.
pub(crate) struct Obj(Map<String, Value>);

impl Obj {
    pub(crate) fn new() -> Obj {
        Obj(Map::new())
    }
    pub(crate) fn put(mut self, key: &str, value: impl Into<Value>) -> Obj {
        self.0.insert(key.to_string(), value.into());
        self
    }
    pub(crate) fn opt<T: Into<Value>>(mut self, key: &str, value: Option<T>) -> Obj {
        if let Some(v) = value {
            self.0.insert(key.to_string(), v.into());
        }
        self
    }
    pub(crate) fn done(self) -> Value {
        Value::Object(self.0)
    }
}
