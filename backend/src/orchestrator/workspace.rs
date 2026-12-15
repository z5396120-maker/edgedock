//! Workspace-level operations: init / clear, task progress reports, master reports and the
//! markdown export.

use super::org::merged_llm_config;
use super::{
    clamp_pct, find_master, id_eq, js_round, js_str, num_str, or_str, sorted_task_idxs, tpl, Obj,
    ALLOWED_REPORT_KINDS, ALLOWED_TASK_STATUSES, R,
};
use crate::store::Store;
use crate::util::{now_iso, now_ms, num, take_chars, to_num, truthy, uid, V};
use serde_json::{json, Map, Value};
use std::cmp::Ordering;

/// JS default parameter `payload = {}`: a missing body (`null` here) counts as an empty object.
pub(crate) fn default_object(payload: &Value) -> Value {
    if payload.is_null() {
        Value::Object(Map::new())
    } else {
        payload.clone()
    }
}

/// `assertArrayField`: absent -> `[]`, anything but an array -> error.
fn array_field(payload: &Value, key: &str) -> Result<Vec<Value>, String> {
    match payload.get(key) {
        None => Ok(Vec::new()),
        Some(Value::Array(items)) => Ok(items.clone()),
        Some(_) => Err(crate::trf!("字段 {key} 必须为数组", "Field {key} must be an array")),
    }
}

pub fn init_workspace(store: &mut Store, payload: &Value) -> R {
    if !payload.is_object() {
        return Err(crate::util::tr("初始化载荷必须为 JSON 对象", "Init payload must be a JSON object").to_string());
    }
    let project_name = payload.s("projectName").trim().to_string();
    if project_name.is_empty() {
        return Err(crate::util::tr("缺少有效的 projectName", "Missing a valid projectName").to_string());
    }

    let prev = &store.state;
    let llm_config: Option<Value> = if payload.at("llmConfig").is_object() {
        Some(merged_llm_config(prev.at("llmConfig"), payload.at("llmConfig")))
    } else {
        prev.get("llmConfig").cloned()
    };
    let model_quotas = match payload.get("modelQuotas") {
        Some(Value::Array(q)) => q.clone(),
        _ => prev.arr("modelQuotas").to_vec(),
    };
    // Present -> must be an array; absent -> keep what the workspace already has.
    let keep_or_take = |key: &str| -> Result<Vec<Value>, String> {
        if payload.get(key).is_some() {
            array_field(payload, key)
        } else {
            Ok(prev.arr(key).to_vec())
        }
    };
    let agents = keep_or_take("agents")?;
    let departments = keep_or_take("departments")?;
    let comm_channels = keep_or_take("commChannels")?;
    let milestones = array_field(payload, "milestones")?;
    let epics = array_field(payload, "epics")?;
    let tracks: Vec<Value> = array_field(payload, "tracks")?
        .into_iter()
        .map(|t| {
            let mut t = if t.is_object() { t } else { Value::Object(Map::new()) };
            if !t.at("logs").is_array() {
                t.set("logs", json!([]));
            }
            t
        })
        .collect();
    let tasks = array_field(payload, "tasks")?;
    let revisions = array_field(payload, "revisions")?;
    let master_messages = array_field(payload, "masterMessages")?;
    let notifications = array_field(payload, "notifications")?;

    store.state = Obj::new()
        .put("projectName", project_name)
        .opt("llmConfig", llm_config)
        .put("modelQuotas", model_quotas)
        .put("agents", agents)
        .put("departments", departments)
        .put("commChannels", comm_channels)
        .put("milestones", milestones)
        .put("epics", epics)
        .put("tracks", tracks)
        .put("tasks", tasks)
        .put("revisions", revisions)
        .put("masterMessages", master_messages)
        .put("notifications", notifications)
        .done();

    store.sync_agent_statuses();
    store.broadcast_state();
    Ok(store.state.clone())
}

pub fn clear_workspace(store: &mut Store) -> R {
    let prev = &store.state;
    let clean_master = match prev.arr("agents").iter().find(|a| a.s("role") == "master") {
        Some(master) => {
            let mut m = master.clone();
            m.set("status", "idle");
            m.del("currentTaskId");
            m.del("currentTrackId");
            m
        }
        None => json!({
            "id": "agent-master",
            "name": crate::util::tr("主控 Agent", "Main agent"),
            "role": "master",
            "title": crate::util::tr("主控 · 规划与调度", "Main · planning & dispatch"),
            "model": prev
                .arr("modelQuotas")
                .first()
                .map(|q| or_str(q, "model", "unknown"))
                .unwrap_or_else(|| "unknown".to_string()),
            "tier": "flagship",
            "status": "idle",
            "avatarColor": "#3b82f6",
            "createdAt": now_iso(),
        }),
    };

    store.state = Obj::new()
        .put("projectName", crate::util::tr("等待主控同步当前计划", "Waiting for the main agent to sync a plan"))
        .opt("llmConfig", prev.get("llmConfig").cloned())
        .put("modelQuotas", prev.arr("modelQuotas").to_vec())
        .put("agents", vec![clean_master])
        .put("departments", json!([]))
        .put("commChannels", json!([]))
        .put("milestones", json!([]))
        .put("epics", json!([]))
        .put("tracks", json!([]))
        .put("tasks", json!([]))
        .put("revisions", json!([]))
        .put("masterMessages", json!([]))
        .put("notifications", json!([]))
        .done();
    store.broadcast_state();
    Ok(store.state.clone())
}

/// Payload: `{ status, progress, outputSummary, tokensUsed, agentId, watch }`.
/// Returns `{ task, track }`.
pub fn report_task_progress(store: &mut Store, task_id: &str, payload: &Value) -> R {
    let payload = &default_object(payload);
    if !payload.is_object() {
        return Err(crate::util::tr("任务进度载荷必须为 JSON 对象", "Progress payload must be a JSON object").to_string());
    }
    let task_idx = store
        .state
        .arr("tasks")
        .iter()
        .position(|t| id_eq(t, "id", task_id))
        .ok_or_else(|| crate::trf!("未找到任务: {task_id}", "Task not found: {task_id}"))?;

    let mut next_status = store.state.arr("tasks")[task_idx].at("status").clone();
    if let Some(status) = payload.get("status") {
        if !status.as_str().map(|s| ALLOWED_TASK_STATUSES.contains(&s)).unwrap_or(false) {
            return Err(crate::trf!("无效的任务状态: {}", "Invalid task status: {}", js_str(Some(status))));
        }
        next_status = status.clone();
    }

    let prev_progress = store.state.arr("tasks")[task_idx].n("progress");
    let mut next_progress = prev_progress;
    if let Some(progress) = payload.get("progress") {
        let value = progress
            .as_f64()
            .filter(|f| progress.is_number() && f.is_finite())
            .ok_or_else(|| crate::util::tr("progress 必须为数字", "progress must be a number").to_string())?;
        next_progress = clamp_pct(value);
    }
    if next_status == "done" && payload.get("progress").is_none() {
        next_progress = 100.0;
    }
    if next_progress == 100.0 && payload.get("status").is_none() {
        next_status = Value::from("done");
    }
    let is_done = next_status == "done";

    {
        let task = &mut store.state.arr_mut("tasks")[task_idx];
        task.set("status", next_status.clone());
        task.set("progress", num(next_progress));
        if next_status == "running" && !task.t("startedAt") {
            task.set("startedAt", now_iso());
        }
        let watch = payload.at("watch");
        if watch.is_object() || watch.is_array() {
            let pid = to_num(watch.at("pid"));
            let total = to_num(watch.at("total"));
            let spec = Obj::new()
                .opt("pid", Some(pid).filter(|p| p.is_finite() && p.fract() == 0.0 && *p > 1.0).map(num))
                .opt("logPath", super::trimmed(watch, "logPath"))
                .opt("total", Some(total).filter(|t| t.is_finite() && *t > 0.0).map(|t| num(js_round(t))))
                .opt("pattern", super::trimmed(watch, "pattern"))
                .done();
            task.set("watch", spec);
            task.set("watchState", "watching");
        }
    }
    if is_done {
        let snapshot = store.state.arr("tasks")[task_idx].clone();
        crate::watcher::record_task_duration(&mut store.state, &snapshot, now_ms());
        let task = &mut store.state.arr_mut("tasks")[task_idx];
        task.del("liveEtaSeconds");
        if task.t("watch") {
            task.set("watchState", "finished");
        }
    }
    {
        let task = &mut store.state.arr_mut("tasks")[task_idx];
        if let Some(summary) = payload.get("outputSummary") {
            if !summary.is_string() {
                return Err(crate::util::tr("outputSummary 必须为字符串", "outputSummary must be a string").to_string());
            }
            task.set("outputSummary", summary.clone());
        }
        task.set("updatedAt", now_iso());
    }

    let mut tokens_used = 0.0;
    if let Some(tokens) = payload.get("tokensUsed") {
        tokens_used = tokens
            .as_f64()
            .filter(|f| f.is_finite() && *f >= 0.0)
            .ok_or_else(|| crate::util::tr("tokensUsed 必须为非负数字", "tokensUsed must be a non-negative number").to_string())?;
    }

    let task = store.state.arr("tasks")[task_idx].clone();
    let task_track_id = task.s("trackId").to_string();
    let target_agent = if payload.t("agentId") {
        payload.at("agentId").clone()
    } else {
        task.at("assignedAgentId").clone()
    };
    let mut agent_model = String::new();
    if let Some(agent) = store
        .state
        .arr_mut("agents")
        .iter_mut()
        .find(|a| target_agent.is_string() && a.at("id") == &target_agent)
    {
        if agent.s("role") == "sub" {
            agent.set("lifecycle", "active");
            match task.get("trackId") {
                Some(tid) => agent.set("lastActiveTrackId", tid.clone()),
                None => agent.del("lastActiveTrackId"),
            }
        }
        agent_model = agent.s("model").to_string();
    }
    if !agent_model.is_empty() && (tokens_used > 0.0 || next_progress > prev_progress) {
        let added = if tokens_used > 0.0 { js_round(tokens_used) } else { 15000.0 };
        let delta = js_round(added / 15000.0).max(1.0);
        store.consume_model_quota(&agent_model, delta, added);
    }

    let track_idx = store.state.arr("tracks").iter().position(|tr| id_eq(tr, "id", &task_track_id));
    if let Some(ti) = track_idx.filter(|ti| store.state.arr("tracks")[*ti].s("status") != "superseded") {
        let (prev_status, code, title) = {
            let tr = &store.state.arr("tracks")[ti];
            (tr.s("status").to_string(), tpl(tr, "code"), tr.get("title").cloned())
        };
        let statuses: Vec<String> = store
            .state
            .arr("tasks")
            .iter()
            .filter(|t| id_eq(t, "trackId", &task_track_id) && t.s("status") != "cancelled")
            .map(|t| t.s("status").to_string())
            .collect();
        let master = find_master(&store.state);

        if !statuses.is_empty() && statuses.iter().all(|s| s == "done") {
            store.state.arr_mut("tracks")[ti].set("status", "review_ready");
            if prev_status != "review_ready" {
                let prompt = Obj::new()
                    .put("id", uid("prompt"))
                    .opt("agentId", master.get("id").cloned())
                    .put("kind", "review")
                    .put("title", crate::trf!("验收确认：{}", "Review: {}", js_str(title.as_ref())))
                    .put("message", crate::util::tr("所有子任务已交付，请确认是否验收通过。", "All steps are delivered. Approve?"))
                    .put("options", json!([crate::util::tr("确认验收通过", "Approve"), crate::util::tr("退回继续修改", "Send back for changes")]))
                    .done();
                store.state.arr_mut("tracks")[ti].set("pendingPrompt", prompt);
                store.push_notification(
                    Obj::new()
                        .put("kind", "review_ready")
                        .put(
                            "title",
                            crate::trf!("{} 汇报：{code} 已完成待验收", "{}: {code} is done and ready for review", or_str(&master, "name", crate::util::tr("主控", "Main"))),
                        )
                        .opt("message", title)
                        .put("trackId", task_track_id.clone())
                        .done(),
                );
            }
        } else if statuses.iter().any(|s| s == "blocked") {
            store.state.arr_mut("tracks")[ti].set("status", "needs_input");
            if prev_status != "needs_input" {
                let message = match task.get("outputSummary") {
                    Some(s) if truthy(s) => Some(s.clone()),
                    _ => task.get("title").cloned(),
                };
                store.push_notification(
                    Obj::new()
                        .put("kind", "needs_input")
                        .put("title", crate::trf!("{code} 需要人工介入", "{code} needs your input"))
                        .opt("message", message)
                        .put("trackId", task_track_id.clone())
                        .done(),
                );
            }
        } else if statuses.iter().any(|s| s == "running") {
            store.state.arr_mut("tracks")[ti].set("status", "running");
        }
        store.state.arr_mut("tracks")[ti].set("updatedAt", now_iso());
    }

    store.sync_agent_statuses();
    store.broadcast_state();
    Ok(json!({
        "task": store.state.arr("tasks")[task_idx],
        "track": track_idx.map(|i| store.state.arr("tracks")[i].clone()).unwrap_or(Value::Null),
    }))
}

/// Payload: `{ content, kind, relatedTrackId, options, pushToast }`. Returns the stored message.
pub fn post_master_report(store: &mut Store, payload: &Value) -> R {
    let payload = &default_object(payload);
    if !payload.is_object() {
        return Err(crate::util::tr("汇报载荷必须为 JSON 对象", "Report payload must be a JSON object").to_string());
    }
    let content = payload.s("content").trim().to_string();
    if content.is_empty() {
        return Err(crate::util::tr("汇报内容 content 不能为空", "Report content can't be empty").to_string());
    }
    // `payload.kind || 'report'`, which must then be one of the allowed strings.
    let kind = or_str(payload, "kind", "report");
    let kind_is_string = !payload.t("kind") || payload.at("kind").is_string();
    if !kind_is_string || !ALLOWED_REPORT_KINDS.contains(&kind.as_str()) {
        return Err(crate::trf!("无效的汇报类型: {kind}", "Invalid report kind: {kind}"));
    }

    let options: Option<Value> = match payload.get("options") {
        None => None,
        Some(Value::Array(items)) if items.iter().all(Value::is_string) => {
            Some(Value::Array(items.clone()))
        }
        Some(_) => return Err(crate::util::tr("options 必须为字符串数组", "options must be an array of strings").to_string()),
    };
    let related: Option<Value> = payload.get("relatedTrackId").filter(|v| truthy(v)).cloned();

    let msg = store.push_master_message(
        Obj::new()
            .put("role", "master")
            .put("kind", kind.clone())
            .put("content", content.clone())
            .opt("relatedTrackId", related.clone())
            .opt("options", options)
            .opt("resolved", (kind == "decision").then_some(false))
            .done(),
    );

    if payload.t("pushToast") {
        let label = or_str(&find_master(&store.state), "name", crate::util::tr("主控", "Main"));
        let decision = kind == "decision";
        store.push_notification(
            Obj::new()
                .put("kind", if decision { "needs_input" } else { "info" })
                .put(
                    "title",
                    if decision { crate::trf!("{label} 请求决策", "{label} needs a decision") } else { crate::trf!("{label} 进度汇报", "{label} progress update") },
                )
                .put("message", take_chars(&content, 120))
                .opt("trackId", related)
                .done(),
        );
    }

    store.broadcast_state();
    Ok(msg)
}

pub fn export_workspace_markdown(state: &Value) -> String {
    let agents = state.arr("agents");
    let departments = state.arr("departments");
    let tracks = state.arr("tracks");
    let tasks = state.arr("tasks");
    let by_order = |a: &&Value, b: &&Value| {
        a.n("order").partial_cmp(&b.n("order")).unwrap_or(Ordering::Equal)
    };

    let active_track_ids: Vec<&str> =
        tracks.iter().filter(|t| t.s("status") != "superseded").map(|t| t.s("id")).collect();
    let active_tasks: Vec<&Value> = tasks
        .iter()
        .filter(|t| {
            t.at("trackId").as_str().map(|id| active_track_ids.contains(&id)).unwrap_or(false)
                && t.s("status") != "cancelled"
        })
        .collect();
    let overall_pct = if active_tasks.is_empty() {
        0.0
    } else {
        js_round(active_tasks.iter().map(|t| t.n("progress")).sum::<f64>() / active_tasks.len() as f64)
    };

    let agent_line = |a: &Value, fallback_title: &str| -> String {
        crate::trf!(
            "{}（{}）· 模型 `{}` · 状态 `{}`",
            "{} ({}) · model `{}` · status `{}`",
            tpl(a, "name"),
            or_str(a, "title", fallback_title),
            or_str(a, "model", "-"),
            or_str(a, "status", "idle")
        )
    };

    let mut lines: Vec<String> = Vec::new();
    lines.push(format!("# {}", or_str(state, "projectName", "EdgeDock Workspace")));
    lines.push(String::new());
    lines.push(crate::trf!(
        "- 整体进度：**{}%**（有效子任务 {} 个）",
        "- Overall progress: **{}%** ({} active steps)",
        num_str(overall_pct),
        active_tasks.len()
    ));
    lines.push(crate::trf!("- 导出时间：{}", "- Exported: {}", now_iso()));
    lines.push(String::new());

    lines.push(crate::util::tr("## 组织架构与 Agent", "## Organization & agents").to_string());
    lines.push(String::new());
    for m in agents.iter().filter(|a| a.s("role") == "master") {
        lines.push(format!("- **Master**: {}", agent_line(m, crate::util::tr("总控", "Main"))));
    }
    for dept in departments {
        let description = if dept.t("description") {
            format!("— {}", tpl(dept, "description"))
        } else {
            String::new()
        };
        lines.push(crate::trf!(
            "- **部门：{}**（{}）{}",
            "- **Department: {}** ({}){}",
            tpl(dept, "name"),
            or_str(dept, "kind", "custom"),
            description
        ));
        for member in agents
            .iter()
            .filter(|a| a.get("departmentId").is_some() && a.get("departmentId") == dept.get("id"))
        {
            lines.push(format!("  - {}", agent_line(member, crate::util::tr("执行体", "Worker"))));
        }
    }
    for a in agents.iter().filter(|a| {
        a.s("role") != "master"
            && (!a.t("departmentId")
                || !departments.iter().any(|d| d.get("id") == a.get("departmentId")))
    }) {
        lines.push(crate::trf!("- **未编组 Agent**: {}", "- **Unassigned agent**: {}", agent_line(a, crate::util::tr("执行体", "Worker"))));
    }
    lines.push(String::new());

    lines.push(crate::util::tr("## 路线图与任务明细", "## Roadmap & tasks").to_string());
    lines.push(String::new());
    let mut milestones: Vec<&Value> = state.arr("milestones").iter().collect();
    milestones.sort_by(by_order);
    for ms in milestones {
        lines.push(format!("### {} {}", or_str(ms, "code", ""), tpl(ms, "title")).trim().to_string());
        if ms.t("summary") {
            lines.push(format!("> {}", tpl(ms, "summary")));
        }
        lines.push(String::new());

        let mut epics: Vec<&Value> = state
            .arr("epics")
            .iter()
            .filter(|e| e.get("milestoneId").is_some() && e.get("milestoneId") == ms.get("id"))
            .collect();
        epics.sort_by(by_order);
        for epic in epics {
            lines.push(
                format!("#### {} {}", or_str(epic, "code", ""), tpl(epic, "title")).trim().to_string(),
            );
            if epic.t("goal") {
                lines.push(crate::trf!("目标：{}", "Goal: {}", tpl(epic, "goal")));
            }
            lines.push(String::new());

            for tr in tracks
                .iter()
                .filter(|tr| tr.get("epicId").is_some() && tr.get("epicId") == epic.get("id"))
            {
                let superseded_note = if tr.s("status") == "superseded" {
                    crate::trf!(
                        " *(已作废{})*",
                        " *(superseded{})*",
                        if tr.t("supersededByTrackId") {
                            crate::trf!("，替代条线: {}", ", replaced by: {}", tpl(tr, "supersededByTrackId"))
                        } else {
                            String::new()
                        }
                    )
                } else {
                    String::new()
                };
                lines.push(
                    format!(
                        "- **{} {}** [{}]{}",
                        or_str(tr, "code", ""),
                        tpl(tr, "title"),
                        tpl(tr, "status"),
                        superseded_note
                    )
                    .trim()
                    .to_string(),
                );
                if tr.t("description") {
                    lines.push(crate::trf!("  - 说明：{}", "  - Description: {}", tpl(tr, "description")));
                }
                let track_id = tr.s("id");
                for i in sorted_task_idxs(state, |t| id_eq(t, "trackId", track_id)) {
                    let t = &tasks[i];
                    let assignee = agents
                        .iter()
                        .find(|a| a.get("id").is_some() && a.get("id") == t.get("assignedAgentId"))
                        .filter(|a| a.t("name"))
                        .map(|a| tpl(a, "name"))
                        .unwrap_or_else(|| or_str(t, "assignedAgentId", crate::util::tr("未指派", "unassigned")));
                    let summary = if t.t("outputSummary") {
                        format!(" — {}", tpl(t, "outputSummary"))
                    } else {
                        String::new()
                    };
                    let progress = match t.get("progress") {
                        None | Some(Value::Null) => "0".to_string(),
                        some => js_str(some),
                    };
                    lines.push(format!(
                        "  - [{}] {} ({}% · @{}){}",
                        tpl(t, "status"),
                        tpl(t, "title"),
                        progress,
                        assignee,
                        summary
                    ));
                }
            }
            lines.push(String::new());
        }
    }

    lines.push(crate::util::tr("## 模型额度与近 1 小时用量", "## Model quotas & last-hour usage").to_string());
    lines.push(String::new());
    let quotas = state.arr("modelQuotas");
    if quotas.is_empty() {
        lines.push(crate::util::tr("- 暂无模型额度数据", "- No model quota data yet").to_string());
    } else {
        lines.push(crate::util::tr("| 模型 | 提供商 | 剩余额度 | 近 1 小时 Tokens | 近 1 小时调用数 | 重置策略 |", "| Model | Provider | Remaining | Tokens (1h) | Calls (1h) | Reset |").to_string());
        lines.push("| --- | --- | --- | --- | --- | --- |".to_string());
        // `value ?? fallback`
        let nullish = |q: &Value, key: &str, fallback: &str| match q.get(key) {
            None | Some(Value::Null) => fallback.to_string(),
            some => js_str(some),
        };
        for q in quotas {
            lines.push(format!(
                "| {} | {} | {}% ({}) | {} | {} | {} |",
                tpl(q, "model"),
                or_str(q, "provider", "-"),
                nullish(q, "remainingPct", "-"),
                or_str(q, "remainingLabel", "-"),
                nullish(q, "usageLastHourTokens", "0"),
                nullish(q, "usageLastHourCalls", "0"),
                or_str(q, "resetLabel", "-")
            ));
        }
    }
    lines.push(String::new());

    lines.join("\n")
}
