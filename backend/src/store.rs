//! Workspace state store: load/save `workspace.json`, SSE fan-out, and the small state helpers
//! every module shares (notifications, master messages, derived agent statuses).

use crate::util::{now_iso, uid, V};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};

/// The store behind one lock. Never hold the lock across a blocking call
/// (spawning a CLI, an HTTP request, a sleep): lock, mutate, unlock, then block.
pub type Shared = Arc<Mutex<Store>>;

pub struct Store {
    pub state: Value,
    data_file: PathBuf,
    subscribers: Vec<Sender<Arc<str>>>,
}

/// A clean, empty workspace. There is no demo data: tracks, tasks and agents only ever come
/// from real sessions (auto-sync) or from MCP/CLI calls.
pub fn create_seed_state() -> Value {
    json!({
        "projectName": crate::util::tr("等待主控同步当前计划", "Waiting for the main agent to sync a plan"),
        "quotaBalanceEnabled": false,
        "harnessSession": null,
        "harnessSessions": [],
        "taskDurations": {},
        "agentMessages": [],
        "llmConfig": {
            "enabled": false,
            "baseUrl": "https://api.openai.com/v1",
            "apiKey": "",
            "models": { "flagship": "", "balanced": "", "fast": "" }
        },
        "modelQuotas": [],
        "agents": [{
            "id": "agent-master",
            "name": crate::util::tr("主控 Agent", "Main agent"),
            "role": "master",
            "title": crate::util::tr("主控 · 规划与调度", "Main · planning & dispatch"),
            "model": "unknown",
            "tier": "flagship",
            "status": "idle",
            "avatarColor": "#3b82f6",
            "createdAt": now_iso()
        }],
        "departments": [],
        "commChannels": [],
        "milestones": [],
        "epics": [],
        "tracks": [],
        "tasks": [],
        "revisions": [],
        "masterMessages": [],
        "notifications": [],
        "pendingAlignment": null
    })
}

/// `EDGEDOCK_DATA_FILE`, else `workspace.json` in the board's data folder.
pub fn default_data_file() -> PathBuf {
    match std::env::var_os("EDGEDOCK_DATA_FILE") {
        Some(p) if !p.is_empty() => {
            let p = PathBuf::from(p);
            if p.is_absolute() {
                p
            } else {
                std::env::current_dir().unwrap_or_default().join(p)
            }
        }
        _ => crate::util::data_dir().join("workspace.json"),
    }
}

impl Store {
    /// Loads the persisted workspace (or creates a clean one) from the default location.
    pub fn open() -> Store {
        Store::open_at(default_data_file())
    }

    pub fn open_at(data_file: PathBuf) -> Store {
        let mut store = Store { state: Value::Null, data_file, subscribers: Vec::new() };
        store.load();
        store
    }

    /// An in-memory store that never touches disk (used by the `debug` subcommands and tests).
    pub fn in_memory(state: Value) -> Store {
        let mut store = Store { state, data_file: PathBuf::new(), subscribers: Vec::new() };
        store.normalize();
        store
    }

    pub fn into_shared(self) -> Shared {
        Arc::new(Mutex::new(self))
    }

    fn load(&mut self) {
        if let Some(dir) = self.data_file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let parsed = std::fs::read_to_string(&self.data_file)
            .ok()
            .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
            .filter(Value::is_object);
        match parsed {
            Some(state) => {
                self.state = state;
                self.normalize();
            }
            None => {
                self.state = create_seed_state();
                self.save();
            }
        }
    }

    /// Fills in fields older workspace files may lack and drops retired ones.
    fn normalize(&mut self) {
        if !self.state.is_object() {
            self.state = create_seed_state();
            return;
        }
        let defaults = create_seed_state();
        for key in [
            "masterMessages",
            "agentMessages",
            "revisions",
            "notifications",
            "agents",
            "departments",
            "commChannels",
            "milestones",
            "epics",
            "tracks",
            "tasks",
            "modelQuotas",
            "harnessSessions",
        ] {
            if !self.state.at(key).is_array() {
                self.state.set(key, json!([]));
            }
        }
        if !self.state.at("taskDurations").is_object() {
            self.state.set("taskDurations", json!({}));
        }
        if !self.state.at("llmConfig").is_object() {
            self.state.set("llmConfig", defaults.at("llmConfig").clone());
        }
        let balance = self.state.t("quotaBalanceEnabled");
        self.state.set("quotaBalanceEnabled", balance);
        for key in ["harnessSession", "pendingAlignment"] {
            if self.state.get(key).is_none() {
                self.state.set(key, Value::Null);
            }
        }
        if !self.state.at("projectName").is_string() {
            self.state.set("projectName", defaults.at("projectName").clone());
        }
        for track in self.state.arr_mut("tracks") {
            if !track.at("logs").is_array() {
                track.set("logs", json!([]));
            }
        }
        // Retired with the demo simulator.
        self.state.del("simulationRunning");
    }

    /// Atomic write (temp file + rename). A store without a data file is memory-only.
    pub fn save(&self) {
        if self.data_file.as_os_str().is_empty() {
            return;
        }
        if let Some(dir) = self.data_file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let tmp = PathBuf::from(format!("{}.{}.tmp", self.data_file.display(), std::process::id()));
        let body = serde_json::to_string_pretty(&self.state).unwrap_or_else(|_| "{}".into());
        if std::fs::write(&tmp, body).is_ok() {
            let _ = std::fs::rename(&tmp, &self.data_file);
        }
    }

    pub fn reset(&mut self) -> &Value {
        self.state = create_seed_state();
        self.save();
        let snapshot = self.state.clone();
        self.emit("state", &snapshot);
        &self.state
    }

    /// Registers an SSE listener. Each received item is one complete, ready-to-write SSE frame.
    pub fn subscribe(&mut self) -> Receiver<Arc<str>> {
        let (tx, rx) = channel();
        self.subscribers.push(tx);
        rx
    }

    /// Sends `event: <event>\ndata: <json>\n\n` to every live listener.
    pub fn emit(&mut self, event: &str, payload: &Value) {
        if self.subscribers.is_empty() {
            return;
        }
        let frame: Arc<str> = Arc::from(format!("event: {event}\ndata: {payload}\n\n"));
        self.subscribers.retain(|tx| tx.send(frame.clone()).is_ok());
    }

    /// Persists the state and pushes it to every SSE listener.
    pub fn broadcast_state(&mut self) {
        self.save();
        if self.subscribers.is_empty() {
            return;
        }
        let frame: Arc<str> = Arc::from(format!("event: state\ndata: {}\n\n", self.state));
        self.subscribers.retain(|tx| tx.send(frame.clone()).is_ok());
    }

    /// Prepends a notification (`id`, `read`, `resolved`, `createdAt` are filled in unless the
    /// caller supplies them), emits a `toast` event and returns the stored item.
    pub fn push_notification(&mut self, notif: Value) -> Value {
        let mut item = json!({
            "id": uid("notif"),
            "read": false,
            "resolved": false,
            "createdAt": now_iso(),
        });
        merge_into(&mut item, &notif);
        self.state.arr_mut("notifications").insert(0, item.clone());
        self.emit("toast", &json!({ "notification": item }));
        item
    }

    /// Appends a master message (`id` and `timestamp` filled in unless supplied) and returns it.
    pub fn push_master_message(&mut self, msg: Value) -> Value {
        let mut item = json!({ "id": uid("msg"), "timestamp": now_iso() });
        merge_into(&mut item, &msg);
        self.state.arr_mut("masterMessages").push(item.clone());
        item
    }

    /// Bumps the usage counters of a model after a call the board itself made.
    pub fn consume_model_quota(&mut self, model_name: &str, delta_pct: f64, added_tokens: f64) {
        if model_name.is_empty() {
            return;
        }
        let Some(quota) = self
            .state
            .arr_mut("modelQuotas")
            .iter_mut()
            .find(|q| q.s("model") == model_name)
        else {
            return;
        };
        if let Some(pct) = quota.opt_n("remainingPct") {
            quota.set("remainingPct", crate::util::num((pct - delta_pct).round().max(5.0)));
        }
        let tokens = quota.n("usageLastHourTokens") + added_tokens;
        quota.set("usageLastHourTokens", crate::util::num(tokens));
        let calls = quota.n("usageLastHourCalls") + 1.0;
        quota.set("usageLastHourCalls", crate::util::num(calls));
        if let Some(last) = quota.arr_mut("hourlyBuckets").last_mut() {
            let v = crate::util::to_num(last) + (added_tokens / 1000.0).round();
            *last = crate::util::num(v);
        }
    }

    /// Marks every open notification and unresolved master message of a track as handled.
    pub fn resolve_track_notifications(&mut self, track_id: &str) {
        for n in self.state.arr_mut("notifications") {
            if n.s("trackId") == track_id && !n.t("resolved") {
                n.set("resolved", true);
                n.set("read", true);
            }
        }
        for m in self.state.arr_mut("masterMessages") {
            if m.s("relatedTrackId") == track_id && m.at("resolved") == &Value::Bool(false) {
                m.set("resolved", true);
            }
        }
    }

    /// Recomputes every agent's `status` / `currentTaskId` / `currentTrackId` from tracks and tasks.
    pub fn sync_agent_statuses(&mut self) {
        struct TrackInfo {
            id: String,
            status: String,
            owner: String,
            prompt_agent: String,
        }
        struct TaskInfo {
            id: String,
            track: String,
            status: String,
            assignee: String,
        }
        let tracks: Vec<TrackInfo> = self
            .state
            .arr("tracks")
            .iter()
            .map(|t| TrackInfo {
                id: t.s("id").to_string(),
                status: t.s("status").to_string(),
                owner: t.s("ownerAgentId").to_string(),
                prompt_agent: t.at("pendingPrompt").s("agentId").to_string(),
            })
            .collect();
        let tasks: Vec<TaskInfo> = self
            .state
            .arr("tasks")
            .iter()
            .map(|t| TaskInfo {
                id: t.s("id").to_string(),
                track: t.s("trackId").to_string(),
                status: t.s("status").to_string(),
                assignee: t.s("assignedAgentId").to_string(),
            })
            .collect();
        let track_status: HashMap<&str, &str> =
            tracks.iter().map(|t| (t.id.as_str(), t.status.as_str())).collect();
        let master_count =
            self.state.arr("agents").iter().filter(|a| a.s("role") == "master").count();
        // (agent id, ownerMasterId, reportsToAgentId) of every sub-agent.
        let subs: Vec<(String, String, String)> = self
            .state
            .arr("agents")
            .iter()
            .filter(|a| a.s("role") == "sub")
            .map(|a| {
                (
                    a.s("id").to_string(),
                    a.s("ownerMasterId").to_string(),
                    a.s("reportsToAgentId").to_string(),
                )
            })
            .collect();

        for agent in self.state.arr_mut("agents") {
            let agent_id = agent.s("id").to_string();
            if agent.s("role") == "master" {
                let owned_subs: HashSet<&str> = subs
                    .iter()
                    .filter(|(_, owner, reports)| {
                        master_count <= 1 || *owner == agent_id || *reports == agent_id
                    })
                    .map(|(id, _, _)| id.as_str())
                    .collect();
                let owned_tracks: Vec<&TrackInfo> = tracks
                    .iter()
                    .filter(|tr| {
                        if tr.status == "superseded" {
                            return false;
                        }
                        if master_count <= 1 || tr.owner == agent_id {
                            return true;
                        }
                        tasks.iter().any(|task| {
                            task.track == tr.id
                                && (task.assignee == agent_id
                                    || owned_subs.contains(task.assignee.as_str()))
                        })
                    })
                    .collect();
                let owned_ids: HashSet<&str> = owned_tracks.iter().map(|t| t.id.as_str()).collect();
                let has_running = owned_tracks.iter().any(|t| t.status == "running")
                    || tasks
                        .iter()
                        .any(|t| owned_ids.contains(t.track.as_str()) && t.status == "running");
                let status = if has_running {
                    "working"
                } else if owned_tracks.iter().any(|t| t.status == "needs_input") {
                    "waiting_human"
                } else if owned_tracks.iter().any(|t| t.status == "review_ready") {
                    "reviewing"
                } else {
                    "idle"
                };
                agent.set("status", status);
                continue;
            }

            let assigned: Vec<&TaskInfo> = tasks
                .iter()
                .filter(|task| {
                    task.assignee == agent_id
                        && matches!(
                            track_status.get(task.track.as_str()),
                            Some(st) if *st != "superseded" && *st != "done"
                        )
                })
                .collect();
            let blocked = assigned.iter().find(|t| t.status == "blocked");
            let running = assigned.iter().find(|t| t.status == "running");
            let review_track = tracks
                .iter()
                .find(|tr| tr.status == "review_ready" && tr.prompt_agent == agent_id);

            if let Some(running) = running {
                agent.set("lifecycle", "active");
                agent.set("lastActiveTrackId", running.track.clone());
                agent.set("status", "working");
                agent.set("currentTaskId", running.id.clone());
                agent.set("currentTrackId", running.track.clone());
            } else if agent.s("lifecycle") == "closed" {
                agent.set("status", "idle");
                agent.del("currentTaskId");
                agent.del("currentTrackId");
            } else if let Some(blocked) = blocked {
                agent.set("status", "waiting_human");
                agent.set("currentTaskId", blocked.id.clone());
                agent.set("currentTrackId", blocked.track.clone());
            } else if let Some(review) = review_track {
                agent.set("status", "reviewing");
                agent.set("currentTrackId", review.id.clone());
                agent.del("currentTaskId");
            } else {
                agent.set("status", "idle");
                agent.del("currentTaskId");
                agent.del("currentTrackId");
            }
        }
    }
}

/// JS object spread: copies every key of `src` onto `dst` (`{ ...dst, ...src }`).
pub fn merge_into(dst: &mut Value, src: &Value) {
    if let (Some(d), Some(s)) = (dst.as_object_mut(), src.as_object()) {
        for (k, v) in s {
            d.insert(k.clone(), v.clone());
        }
    }
}
