//! Org chart: departments, communication channels, agent placement, sub-agent lifecycle,
//! and the LLM settings.

use super::plan::infer_model_for_client;
use super::{id_eq, js_str, or_str, tpl, Obj, R, TIERS};
use crate::store::{merge_into, Store};
use crate::util::{now_iso, truthy, uid, V};
use regex::Regex;
use serde_json::{json, Map, Value};

/// `state.llmConfig = { ...old, ...new, models: { ...old.models, ...new.models } }`.
pub(crate) fn merged_llm_config(prev: &Value, incoming: &Value) -> Value {
    let mut merged = if prev.is_object() { prev.clone() } else { Value::Object(Map::new()) };
    merge_into(&mut merged, incoming);
    let mut models = Value::Object(Map::new());
    merge_into(&mut models, prev.at("models"));
    merge_into(&mut models, incoming.at("models"));
    merged.set("models", models);
    merged
}

pub fn update_settings(store: &mut Store, llm_config: &Value) -> R {
    let merged = merged_llm_config(store.state.at("llmConfig"), llm_config);
    store.state.set("llmConfig", merged.clone());
    store.broadcast_state();
    Ok(merged)
}

/// Body: `{ name, kind, color, description }`.
pub fn create_department(store: &mut Store, body: &Value) -> R {
    let name = body.s("name").trim();
    if name.is_empty() {
        return Err(crate::util::tr("请输入部门名称", "Enter a department name").to_string());
    }
    let kind = body.s("kind");
    let dept = json!({
        "id": uid("dept"),
        "name": name,
        "kind": if matches!(kind, "execution" | "review" | "custom") { kind } else { "custom" },
        "color": match body.get("color") {
            Some(c) if truthy(c) => c.clone(),
            _ => Value::from("#7c3aed"),
        },
        "description": body.s("description").trim(),
    });
    store.state.arr_mut("departments").push(dept.clone());
    store.broadcast_state();
    Ok(dept)
}

/// Body: `{ departmentId, reportsToAgentId, title, model, tier }` (only present keys apply).
pub fn update_agent_org(store: &mut Store, agent_id: &str, body: &Value) -> R {
    let idx = store
        .state
        .arr("agents")
        .iter()
        .position(|a| id_eq(a, "id", agent_id))
        .ok_or_else(|| crate::util::tr("未找到目标 Agent", "Agent not found").to_string())?;

    if let Some(dept_id) = body.get("departmentId") {
        let dept_color = dept_id.as_str().filter(|s| !s.is_empty()).and_then(|id| {
            store
                .state
                .arr("departments")
                .iter()
                .find(|d| id_eq(d, "id", id))
                .map(|d| d.get("color").cloned())
        });
        let agent = &mut store.state.arr_mut("agents")[idx];
        if truthy(dept_id) {
            agent.set("departmentId", dept_id.clone());
        } else {
            agent.del("departmentId");
        }
        if let Some(color) = dept_color {
            if agent.s("role") == "sub" {
                match color {
                    Some(c) => agent.set("avatarColor", c),
                    None => agent.del("avatarColor"),
                }
            }
        }
    }
    let agent = &mut store.state.arr_mut("agents")[idx];
    if let Some(reports_to) = body.get("reportsToAgentId") {
        if truthy(reports_to) {
            agent.set("reportsToAgentId", reports_to.clone());
        } else {
            agent.del("reportsToAgentId");
        }
    }
    let title = body.s("title").trim();
    if !title.is_empty() {
        agent.set("title", title);
    }
    let model = body.s("model").trim();
    if !model.is_empty() {
        agent.set("model", model);
    }
    if TIERS.contains(&body.s("tier")) {
        agent.set("tier", body.s("tier"));
    }

    let out = agent.clone();
    store.broadcast_state();
    Ok(out)
}

/// Body: `{ fromId, toId, direction, rule }`.
pub fn create_comm_channel(store: &mut Store, body: &Value) -> R {
    if !body.t("fromId") || !body.t("toId") {
        return Err(crate::util::tr("请选择源节点与目标节点", "Pick a source and a target").to_string());
    }
    let channel = json!({
        "id": uid("ch"),
        "fromId": body.at("fromId"),
        "toId": body.at("toId"),
        "direction": if body.s("direction") == "two_way" { "two_way" } else { "one_way" },
        "rule": or_str(body, "rule", crate::util::tr("协同汇报与结果流转", "Reports and results flow")).trim(),
        "enabled": true,
    });
    store.state.arr_mut("commChannels").push(channel.clone());
    store.broadcast_state();
    Ok(channel)
}

pub fn toggle_comm_channel(store: &mut Store, channel_id: &str) -> R {
    let channel = store
        .state
        .arr_mut("commChannels")
        .iter_mut()
        .find(|c| id_eq(c, "id", channel_id))
        .ok_or_else(|| crate::util::tr("未找到沟通渠道", "Channel not found").to_string())?;
    let enabled = !channel.t("enabled");
    channel.set("enabled", enabled);
    let out = channel.clone();
    store.broadcast_state();
    Ok(out)
}

pub fn delete_comm_channel(store: &mut Store, channel_id: &str) -> R {
    store.state.arr_mut("commChannels").retain(|c| !id_eq(c, "id", channel_id));
    store.broadcast_state();
    Ok(json!({ "deleted": channel_id }))
}

fn lowered_set(list: &[Value]) -> Vec<String> {
    list.iter().map(|s| js_str(Some(s)).trim().to_lowercase()).collect()
}

/// Payload: `{ trackId, masterId, addAgent: { name, dept, title, model }, closeAgents, reopenAgents }`.
pub fn update_sub_agent_lifecycle(store: &mut Store, payload: &Value) -> R {
    let track_id: Option<Value> = payload.get("trackId").filter(|v| truthy(v)).cloned();
    let master: Option<Value> = {
        let state = &store.state;
        let agents = state.arr("agents");
        let track_owner = payload
            .opt_s("trackId")
            .and_then(|tid| state.arr("tracks").iter().find(|t| id_eq(t, "id", tid)))
            .and_then(|t| t.opt_s("ownerAgentId"));
        payload
            .opt_s("masterId")
            .and_then(|id| agents.iter().find(|a| id_eq(a, "id", id)))
            .or_else(|| track_owner.and_then(|id| agents.iter().find(|a| id_eq(a, "id", id))))
            .or_else(|| agents.iter().find(|a| a.s("role") == "master"))
            .or_else(|| agents.first())
            .cloned()
    };
    let master_id: Option<String> = master.as_ref().and_then(|m| m.opt_s("id")).map(str::to_string);

    let add = payload.at("addAgent");
    if add.t("name") {
        let name = tpl(add, "name").trim().to_string();
        if !name.is_empty() {
            let name_lower = name.to_lowercase();
            let existing = store.state.arr_mut("agents").iter_mut().find(|a| {
                a.s("role") == "sub"
                    && a.s("name").to_lowercase() == name_lower
                    && match &master_id {
                        None => master.is_none(),
                        Some(mid) => {
                            id_eq(a, "ownerMasterId", mid) || id_eq(a, "reportsToAgentId", mid)
                        }
                    }
            });
            if let Some(agent) = existing {
                agent.set("lifecycle", "active");
                if let Some(tid) = &track_id {
                    agent.set("lastActiveTrackId", tid.clone());
                }
            } else {
                let dept_hint = or_str(add, "dept", "execution");
                let is_review = dept_hint == "review"
                    || Regex::new("(?i)审|review|qa").map(|r| r.is_match(&dept_hint)).unwrap_or(false);
                let dept_name = match dept_hint.as_str() {
                    "review" => crate::util::tr("复审验收", "Review").to_string(),
                    "execution" => crate::util::tr("执行协作", "Execution").to_string(),
                    other => other.to_string(),
                };
                let existing_dept = store
                    .state
                    .arr("departments")
                    .iter()
                    .find(|d| id_eq(d, "name", &dept_name))
                    .cloned();
                let dept = match existing_dept {
                    Some(d) => d,
                    None => {
                        let d = json!({
                            "id": uid("dept"),
                            "name": dept_name,
                            "kind": if is_review { "review" } else { "execution" },
                            "color": if is_review { "#f59e0b" } else { "#10b981" },
                            "description": crate::trf!(
                                "{dept_name}（由 {} 实时调度）",
                                "{dept_name} (dispatched live by {})",
                                master.as_ref().map(|m| or_str(m, "name", crate::util::tr("主控", "Main"))).unwrap_or_else(|| crate::util::tr("主控", "Main").into())
                            ),
                        });
                        store.state.arr_mut("departments").push(d.clone());
                        d
                    }
                };
                let default_title = if is_review { crate::util::tr("协作成员 · 复审", "Member · review") } else { crate::util::tr("协作成员 · 执行", "Member · execution") };
                let model = match add.get("model") {
                    Some(m) if truthy(m) => m.clone(),
                    _ => Value::from(infer_model_for_client(&name, store.state.arr("modelQuotas"))),
                };
                let agent = Obj::new()
                    .put("id", uid("agent"))
                    .put("name", name)
                    .put("role", "sub")
                    .put(
                        "title",
                        match add.get("title") {
                            Some(t) if truthy(t) => t.clone(),
                            _ => Value::from(default_title),
                        },
                    )
                    .put("model", model)
                    .put("tier", if is_review { "fast" } else { "balanced" })
                    .put("status", "idle")
                    .opt("avatarColor", dept.get("color").cloned())
                    .opt("departmentId", dept.get("id").cloned())
                    .opt("ownerMasterId", master_id.clone())
                    .put("lifecycle", "active")
                    .opt("lastActiveTrackId", track_id.clone())
                    .opt("reportsToAgentId", master_id.clone())
                    .put("createdAt", now_iso())
                    .done();
                store.state.arr_mut("agents").push(agent);
            }
        }
    }

    let close_set = lowered_set(payload.arr("closeAgents"));
    let reopen_set = lowered_set(payload.arr("reopenAgents"));

    for agent in store.state.arr_mut("agents") {
        if agent.s("role") != "sub" {
            continue;
        }
        let id_low = agent.s("id").to_lowercase();
        let name_low = agent.s("name").to_lowercase();
        if close_set.contains(&id_low) || close_set.contains(&name_low) {
            agent.set("lifecycle", "closed");
            agent.set("status", "idle");
            agent.del("currentTaskId");
            agent.del("currentTrackId");
        }
        if reopen_set.contains(&id_low) || reopen_set.contains(&name_low) {
            agent.set("lifecycle", "active");
            if let Some(tid) = &track_id {
                agent.set("lastActiveTrackId", tid.clone());
            }
        }
    }

    store.sync_agent_statuses();
    store.broadcast_state();
    Ok(json!({ "ok": true, "agents": store.state.arr("agents") }))
}
