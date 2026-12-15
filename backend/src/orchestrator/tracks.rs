//! Track version state machine: fork, restore, and human responses.

use super::{id_eq, js_str, num_str, or_str, pick_agent_for_tier, sorted_task_idxs, tpl, Obj, R};
use super::find_master;
use crate::store::Store;
use crate::util::{now_iso, num, uid, V};
use regex::Regex;
use serde_json::{json, Value};

fn ordered_unique(items: impl Iterator<Item = String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for item in items {
        if !out.contains(&item) {
            out.push(item);
        }
    }
    out
}

/// Body: `{ title, description, changeReason, tasks, modifiedBy }`.
pub fn fork_track(store: &mut Store, track_id: &str, body: &Value) -> R {
    let old_idx = store
        .state
        .arr("tracks")
        .iter()
        .position(|t| id_eq(t, "id", track_id))
        .ok_or_else(|| crate::util::tr("未找到目标计划条线", "Plan track not found").to_string())?;

    let master = find_master(&store.state);
    let master_id = master.at("id").clone();
    let actor = match body.opt_s("modifiedBy") {
        Some(s) => s.to_string(),
        None => crate::trf!("{} (主控 · {})", "{} (main · {})", tpl(&master, "name"), tpl(&master, "model")),
    };
    let now = now_iso();

    let (old_lineage, old_version, old_epic, old_code, old_title, old_desc) = {
        let t = &store.state.arr("tracks")[old_idx];
        (
            t.get("lineageId").cloned(),
            t.n("version"),
            t.get("epicId").cloned(),
            t.get("code").cloned(),
            tpl(t, "title"),
            t.s("description").to_string(),
        )
    };
    let old_code_str = js_str(old_code.as_ref());

    // Max version across the entire lineage so restore/fork never collides.
    let max_version = store
        .state
        .arr("tracks")
        .iter()
        .filter(|t| t.get("lineageId") == old_lineage.as_ref())
        .map(|t| t.n("version"))
        .fold(old_version, f64::max);
    let next_version = max_version + 1.0;
    let (old_v, next_v) = (num_str(old_version), num_str(next_version));

    let new_track_id = uid("track");
    let reason_raw = or_str(body, "changeReason", crate::util::tr("计划调整", "Plan change"));

    // Mark the old track superseded and freeze its unfinished tasks.
    {
        let t = &mut store.state.arr_mut("tracks")[old_idx];
        t.set("status", "superseded");
        t.set("supersededAt", now.clone());
        t.set("supersededByTrackId", new_track_id.clone());
        t.set("updatedAt", now.clone());
        t.del("pendingPrompt");
        t.arr_mut("logs").push(json!({
            "id": uid("log"),
            "timestamp": now,
            "agentId": master_id,
            "type": "fork",
            "message": crate::trf!("条线已作废并分叉为 v{next_v}。原因：{reason_raw}", "Track superseded and forked as v{next_v}. Reason: {reason_raw}"),
        }));
    }

    let mut old_tasks: Vec<Value> = Vec::new();
    for t in store.state.arr_mut("tasks") {
        if !id_eq(t, "trackId", track_id) {
            continue;
        }
        if t.s("status") != "done" {
            t.set("status", "cancelled");
            if !t.t("outputSummary") {
                t.set("outputSummary", crate::trf!("随 v{old_v} 条线作废而终止", "Stopped when track v{old_v} was superseded"));
            }
        }
        old_tasks.push(
            Obj::new()
                .opt("title", t.get("title").cloned())
                .opt("detail", t.get("detail").cloned())
                .opt("assignedAgentId", t.get("assignedAgentId").cloned())
                .done(),
        );
    }

    let incoming: Vec<Value> = if body.arr("tasks").is_empty() {
        old_tasks.clone()
    } else {
        body.arr("tasks").to_vec()
    };

    let title = or_str(body, "title", &format!("{old_title} (v{next_v})")).trim().to_string();
    let description = match body.get("description") {
        Some(Value::String(s)) => s.trim().to_string(),
        _ => old_desc.trim().to_string(),
    };
    let change_reason =
        or_str(body, "changeReason", crate::util::tr("根据最新进展调整实施路径", "Adjusted the approach based on recent progress")).trim().to_string();

    let new_track = Obj::new()
        .put("id", new_track_id.clone())
        .opt("epicId", old_epic.clone())
        .opt("code", old_code)
        .put("title", title.clone())
        .put("description", description)
        .put("version", num(next_version))
        .opt("lineageId", old_lineage)
        .put("status", "running")
        .put("supersedesTrackId", track_id)
        .put("changeReason", change_reason.clone())
        .put("modifiedBy", actor.clone())
        .put("createdAt", now.clone())
        .put("updatedAt", now.clone())
        .put(
            "logs",
            json!([{
                "id": uid("log"),
                "timestamp": now,
                "agentId": master_id,
                "type": "fork",
                "message": crate::trf!("从 v{old_v} 分叉创建新条线 v{next_v}。变更原因：{reason_raw}", "Forked new track v{next_v} from v{old_v}. Reason: {reason_raw}"),
            }]),
        )
        .done();
    store.state.arr_mut("tracks").push(new_track.clone());

    for (idx, nt) in incoming.iter().enumerate() {
        let wanted = nt.s("assignedAgentId");
        let assignee = if !wanted.is_empty()
            && store.state.arr("agents").iter().any(|a| id_eq(a, "id", wanted))
        {
            Value::from(wanted)
        } else {
            pick_agent_for_tier(&store.state, "balanced")
        };
        let task = json!({
            "id": uid("task"),
            "trackId": new_track_id,
            "title": or_str(nt, "title", &crate::trf!("步骤 {}", "Step {}", idx + 1)).trim(),
            "detail": or_str(nt, "detail", "").trim(),
            "assignedAgentId": assignee,
            "status": if idx == 0 { "running" } else { "todo" },
            "progress": if idx == 0 { 10 } else { 0 },
            "order": idx + 1,
        });
        store.state.arr_mut("tasks").push(task);
    }

    // Structured task diff for the changelog.
    let old_titles = ordered_unique(old_tasks.iter().map(|t| t.s("title").trim().to_string()));
    let new_titles = ordered_unique(incoming.iter().map(|t| or_str(t, "title", "").trim().to_string()));
    let kept: Vec<&String> = new_titles.iter().filter(|t| old_titles.contains(t)).collect();
    let added: Vec<&String> = new_titles.iter().filter(|t| !old_titles.contains(t)).collect();
    let removed: Vec<&String> = old_titles.iter().filter(|t| !new_titles.contains(t)).collect();

    let revision = Obj::new()
        .put("id", uid("rev"))
        .put("timestamp", now.clone())
        .opt("epicId", old_epic)
        .put("oldTrackId", track_id)
        .put("newTrackId", new_track_id.clone())
        .put("oldVersion", num(old_version))
        .put("newVersion", num(next_version))
        .put("reason", change_reason.clone())
        .put("actor", actor)
        .put("addedTasks", json!(added))
        .put("removedTasks", json!(removed))
        .put("keptTasks", json!(kept))
        .done();
    store.state.arr_mut("revisions").insert(0, revision);

    let master_name = tpl(&master, "name");
    store.resolve_track_notifications(track_id);
    store.push_notification(json!({
        "trackId": new_track_id,
        "agentId": master_id,
        "kind": "plan_forked",
        "title": crate::trf!("{master_name} 汇报：{old_code_str} 已分叉为 v{next_v}", "{master_name}: {old_code_str} forked as v{next_v}"),
        "message": crate::trf!("旧条线 v{old_v} 已作废归档，新条线「{title}」已开始执行。", "Track v{old_v} archived as superseded; new track \"{title}\" has started."),
    }));
    store.push_master_message(json!({
        "role": "master",
        "kind": "fork",
        "relatedTrackId": new_track_id,
        "content": crate::trf!(
            "我已将 {old_code_str} 从 v{old_v} 分叉为 v{next_v}（「{title}」），旧条线已作废保留。变更原因：{change_reason}",
            "I forked {old_code_str} from v{old_v} to v{next_v} (\"{title}\"); the old track is kept as superseded. Reason: {change_reason}"
        ),
    }));

    store.sync_agent_statuses();
    store.broadcast_state();
    Ok(new_track)
}

pub fn restore_track(store: &mut Store, superseded_track_id: &str) -> R {
    let state = &store.state;
    let target = state
        .arr("tracks")
        .iter()
        .find(|t| id_eq(t, "id", superseded_track_id))
        .ok_or_else(|| crate::util::tr("未找到要恢复的历史条线", "Track to restore not found").to_string())?;

    // Currently active (non-superseded) track of the same lineage, if any.
    let active_in_lineage = state.arr("tracks").iter().find(|t| {
        t.get("lineageId") == target.get("lineageId") && t.s("status") != "superseded"
    });
    let base_id = active_in_lineage.unwrap_or(target).s("id").to_string();

    let tasks: Vec<Value> = sorted_task_idxs(state, |t| id_eq(t, "trackId", superseded_track_id))
        .into_iter()
        .map(|i| {
            let t = &state.arr("tasks")[i];
            Obj::new()
                .opt("title", t.get("title").cloned())
                .opt("detail", t.get("detail").cloned())
                .opt("assignedAgentId", t.get("assignedAgentId").cloned())
                .done()
        })
        .collect();

    let suffix = Regex::new(r"\s*\((已恢复自|restored from) v[0-9]+\)$").map_err(|e| e.to_string())?;
    let clean_title = suffix.replace(target.s("title"), "").to_string();
    let version = tpl(target, "version");
    let body = Obj::new()
        .put("title", crate::trf!("{clean_title} (已恢复自 v{version})", "{clean_title} (restored from v{version})"))
        .opt("description", target.get("description").cloned())
        .put(
            "changeReason",
            crate::trf!("人工决策：从历史作废条线 v{version} 恢复方案并重新激活执行。", "Your call: restored the plan from superseded track v{version} and resumed it."),
        )
        .put("modifiedBy", crate::util::tr("人工恢复操作", "Manual restore"))
        .put("tasks", tasks)
        .done();
    fork_track(store, &base_id, &body)
}

/// Body: `{ action: "reply" | "approve" | "reject", message, selectedOption }`.
pub fn respond_to_track(store: &mut Store, track_id: &str, body: &Value) -> R {
    let track_idx = store
        .state
        .arr("tracks")
        .iter()
        .position(|t| id_eq(t, "id", track_id))
        .ok_or_else(|| crate::util::tr("未找到计划条线", "Plan track not found").to_string())?;

    let action = body.s("action");
    if !matches!(action, "reply" | "approve" | "reject") {
        return Err(crate::trf!("未知操作: {}", "Unknown action: {}", tpl(body, "action")));
    }

    let master_id = find_master(&store.state).at("id").clone();
    let now = now_iso();
    let task_idxs = sorted_task_idxs(&store.state, |t| id_eq(t, "trackId", track_id));
    let message = body.opt_s("message");
    let selected = body.opt_s("selectedOption");

    let log = |kind: &str, text: String| {
        json!({
            "id": uid("log"),
            "timestamp": now,
            "agentId": master_id,
            "type": kind,
            "message": text,
        })
    };

    match action {
        "reply" => {
            let parts: Vec<&str> = [selected, message].into_iter().flatten().collect();
            let decision = if parts.is_empty() {
                crate::util::tr("已确认继续执行", "Confirmed, continue").to_string()
            } else {
                parts.join(" — ")
            };
            let entry = log(
                "decision",
                crate::trf!("人工反馈已确认：「{decision}」。主控已通知相关 Sub-Agent 恢复执行。", "Your answer: \"{decision}\". The main agent told the sub-agents to resume."),
            );
            let track = &mut store.state.arr_mut("tracks")[track_idx];
            track.arr_mut("logs").push(entry);
            track.del("pendingPrompt");
            track.set("status", "running");
            track.set("updatedAt", now.clone());

            let tasks = store.state.arr_mut("tasks");
            if let Some(i) = task_idxs.iter().copied().find(|i| tasks[*i].s("status") == "blocked") {
                let progress = tasks[i].n("progress").max(50.0);
                tasks[i].set("status", "running");
                tasks[i].set("progress", num(progress));
            } else if let Some(i) =
                task_idxs.iter().copied().find(|i| tasks[*i].s("status") == "todo")
            {
                tasks[i].set("status", "running");
                tasks[i].set("progress", 10);
            }
        }
        "approve" => {
            {
                let track = &mut store.state.arr_mut("tracks")[track_idx];
                track.set("status", "done");
                track.del("pendingPrompt");
                track.set("updatedAt", now.clone());
            }
            let tasks = store.state.arr_mut("tasks");
            for i in &task_idxs {
                if tasks[*i].s("status") != "cancelled" {
                    tasks[*i].set("status", "done");
                    tasks[*i].set("progress", 100);
                }
            }
            let note = match message {
                Some(m) => crate::trf!("备注：{m}", "Note: {m}"),
                None => crate::util::tr("本条线已归档为已完成。", "Track archived as done.").to_string(),
            };
            let entry = log("decision", crate::trf!("人工验收通过！{note}", "Approved! {note}"));
            store.state.arr_mut("tracks")[track_idx].arr_mut("logs").push(entry);
        }
        _ => {
            {
                let track = &mut store.state.arr_mut("tracks")[track_idx];
                track.set("status", "running");
                track.del("pendingPrompt");
                track.set("updatedAt", now.clone());
            }
            if let Some(i) = task_idxs.last().copied() {
                let tasks = store.state.arr_mut("tasks");
                tasks[i].set("status", "running");
                tasks[i].set("progress", 70);
            }
            let entry = log(
                "warning",
                crate::trf!(
                    "验收打回修改：{}",
                    "Sent back for changes: {}",
                    message.unwrap_or(crate::util::tr("请补充边界测试与交互细节后重新提交。", "Add edge-case tests and interaction details, then resubmit."))
                ),
            );
            store.state.arr_mut("tracks")[track_idx].arr_mut("logs").push(entry);
        }
    }
    store.resolve_track_notifications(track_id);

    store.sync_agent_statuses();
    store.broadcast_state();
    Ok(store.state.arr("tracks")[track_idx].clone())
}
