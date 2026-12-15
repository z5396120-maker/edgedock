//! Quick-start plans pushed by a master agent (MCP / CLI / HTTP), with multi-main-thread
//! isolation: concurrent sessions each keep their own master, track and sub-agent branch.

use super::workspace::default_object;
use super::{
    clamp_pct, id_eq, js_str, or_str, recompute_track_status, tpl, trimmed, Obj,
    ALLOWED_TASK_STATUSES, R,
};
use crate::store::{create_seed_state, Store};
use crate::util::{now_iso, num, truthy, uid, V};
use regex::Regex;
use serde_json::{json, Map, Value};

const MASTER_COLORS: [&str; 4] = ["#3b82f6", "#8b5cf6", "#10b981", "#f59e0b"];
/// Where the board is open, for the agent to show the user.
fn board_url() -> String {
    format!("{}/", crate::util::board_url())
}
const FALLBACK_MASTER_ID: &str = "agent-master";

fn matches(pattern: &str, text: &str) -> bool {
    Regex::new(pattern).map(|r| r.is_match(text)).unwrap_or(false)
}

fn make_master_id(name: &str) -> String {
    let lower = name.trim().to_lowercase();
    let mut slug = String::new();
    let mut in_gap = false;
    for c in lower.chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            slug.push(c);
            in_gap = false;
        } else if !in_gap {
            slug.push('-');
            in_gap = true;
        }
    }
    let slug = slug.strip_prefix('-').unwrap_or(&slug);
    let slug = slug.strip_suffix('-').unwrap_or(slug);
    if slug.is_empty() {
        uid("agent-master")
    } else {
        format!("agent-master-{slug}")
    }
}

pub(crate) fn infer_model_for_client(name: &str, quotas: &[Value]) -> String {
    let lower = name.to_lowercase();
    let find = |pattern: &str| -> Option<String> {
        quotas.iter().find(|q| matches(pattern, q.s("model"))).map(|q| tpl(q, "model"))
    };
    if matches("claude|fable|opus|sonnet|haiku", &lower) {
        if let Some(model) = find("(?i)claude|fable|opus|sonnet") {
            return model;
        }
    }
    if matches("codex|gpt|openai", &lower) {
        if let Some(model) = find("(?i)gpt|codex") {
            return model;
        }
    }
    quotas.first().map(|q| or_str(q, "model", "unknown")).unwrap_or_else(|| "unknown".to_string())
}

fn is_master_alias(lower_name: &str, master_lower: &str) -> bool {
    lower_name == master_lower || lower_name == "master" || lower_name == "主控"
}

fn master_channel(master_id: &str, dept_id: &str) -> Value {
    json!({
        "id": uid("ch"),
        "fromId": master_id,
        "toId": dept_id,
        "direction": "two_way",
        "rule": crate::util::tr("计划调度与结果回传", "Plan dispatch & results"),
        "enabled": true,
    })
}

struct RealOrg {
    /// `agents[0]` is the master.
    agents: Vec<Value>,
    departments: Vec<Value>,
    comm_channels: Vec<Value>,
}

/// Builds the org of a fresh workspace from `payload.master`, `payload.org` and `steps[].agent`.
fn build_real_org_for_plan(payload: &Value, quotas: &[Value]) -> RealOrg {
    let spec = payload.at("master");
    let master_name = trimmed(spec, "name")
        .or_else(|| trimmed(payload, "sourceClient"))
        .unwrap_or_else(|| crate::util::tr("主控 Agent", "Main agent").to_string());
    let master_title = trimmed(spec, "title").unwrap_or_else(|| crate::util::tr("主控 · 规划与调度", "Main · planning & dispatch").to_string());
    let master_model =
        trimmed(spec, "model").unwrap_or_else(|| infer_model_for_client(&master_name, quotas));
    let master_id = make_master_id(&master_name);

    let mut agents = vec![json!({
        "id": master_id,
        "name": master_name,
        "role": "master",
        "title": master_title,
        "model": master_model,
        "tier": "flagship",
        "status": "planning",
        "avatarColor": MASTER_COLORS[0],
        "createdAt": now_iso(),
    })];
    let mut departments: Vec<Value> = Vec::new();
    let mut comm_channels: Vec<Value> = Vec::new();

    if !payload.arr("org").is_empty() {
        for (d_idx, dept_spec) in payload.arr("org").iter().enumerate() {
            let Some(dept_name) = trimmed(dept_spec, "dept") else { continue };
            let kind = match dept_spec.s("kind") {
                k @ ("review" | "execution" | "custom") => k,
                _ if matches("(?i)审|review|qa|质检", &dept_name) => "review",
                _ => "execution",
            };
            let color = trimmed(dept_spec, "color").unwrap_or_else(|| {
                match kind {
                    "review" => "#f59e0b",
                    "execution" => "#10b981",
                    _ => "#3b82f6",
                }
                .to_string()
            });
            let dept_id = uid("dept");
            let mut lead_agent_id: Option<String> = None;

            for (a_idx, agent_spec) in dept_spec.arr("agents").iter().enumerate() {
                let Some(agent_name) = trimmed(agent_spec, "name") else { continue };
                let agent_id = uid("agent");
                if a_idx == 0 {
                    lead_agent_id = Some(agent_id.clone());
                }
                let reports_to =
                    if a_idx == 0 { Some(master_id.clone()) } else { lead_agent_id.clone() };
                agents.push(
                    Obj::new()
                        .put("id", agent_id)
                        .put("name", agent_name.clone())
                        .put("role", "sub")
                        .put(
                            "title",
                            trimmed(agent_spec, "title").unwrap_or_else(|| {
                                if kind == "review" { crate::util::tr("协作成员 · 复审", "Member · review") } else { crate::util::tr("协作成员 · 执行", "Member · execution") }
                                    .to_string()
                            }),
                        )
                        .put(
                            "model",
                            trimmed(agent_spec, "model")
                                .unwrap_or_else(|| infer_model_for_client(&agent_name, quotas)),
                        )
                        .put("tier", if kind == "review" { "fast" } else { "balanced" })
                        .put("status", "idle")
                        .put("avatarColor", color.clone())
                        .put("departmentId", dept_id.clone())
                        .put("ownerMasterId", master_id.clone())
                        .put("lifecycle", "active")
                        .opt("reportsToAgentId", reports_to)
                        .put("createdAt", now_iso())
                        .done(),
                );
            }

            departments.push(
                Obj::new()
                    .put("id", dept_id.clone())
                    .put("name", dept_name.clone())
                    .put("kind", kind)
                    .put("color", color)
                    .opt("leadAgentId", lead_agent_id)
                    .put("description", crate::trf!("{dept_name}（由 {master_name} 实时调度）", "{dept_name} (dispatched live by {master_name})"))
                    .done(),
            );
            comm_channels.push(master_channel(&master_id, &dept_id));
            if d_idx > 0 && departments[0].s("kind") == "execution" && kind == "review" {
                comm_channels.push(json!({
                    "id": uid("ch"),
                    "fromId": departments[0].at("id"),
                    "toId": dept_id,
                    "direction": "one_way",
                    "rule": crate::util::tr("执行产出移交复审", "Hand off output for review"),
                    "enabled": true,
                }));
            }
        }
        return RealOrg { agents, departments, comm_channels };
    }

    // Derive the real departments / sub-agents purely from steps[].agent.
    let mut seen_subs: Vec<String> = Vec::new();
    let master_lower = master_name.to_lowercase();

    for step in payload.arr("steps") {
        let Some(raw_agent) = trimmed(step, "agent") else { continue };
        let agent_lower = raw_agent.to_lowercase();
        if is_master_alias(&agent_lower, &master_lower) || seen_subs.contains(&agent_lower) {
            continue;
        }

        let raw_dept = step.s("dept").trim();
        let (dept_name, kind, color) = match raw_dept {
            "review" => (crate::util::tr("复审验收", "Review"), "review", "#f59e0b"),
            "execution" => (crate::util::tr("执行协作", "Execution"), "execution", "#10b981"),
            "" => (crate::util::tr("协作执行", "Execution"), "execution", "#10b981"),
            other => {
                if matches("(?i)审|review|qa", other) {
                    (other, "review", "#f59e0b")
                } else {
                    (other, "custom", "#3b82f6")
                }
            }
        };

        let agent_id = uid("agent");
        let dept_id = match departments.iter().find(|d| id_eq(d, "name", dept_name)) {
            Some(d) => d.s("id").to_string(),
            None => {
                let dept_id = uid("dept");
                departments.push(json!({
                    "id": dept_id,
                    "name": dept_name,
                    "kind": kind,
                    "color": color,
                    "leadAgentId": agent_id,
                    "description": crate::trf!("{dept_name}（由 {master_name} 实时调度）", "{dept_name} (dispatched live by {master_name})"),
                }));
                comm_channels.push(master_channel(&master_id, &dept_id));
                dept_id
            }
        };

        agents.push(json!({
            "id": agent_id,
            "name": raw_agent,
            "role": "sub",
            "title": if kind == "review" { crate::util::tr("协作成员 · 复审", "Member · review") } else { crate::util::tr("协作成员 · 执行", "Member · execution") },
            "model": infer_model_for_client(&raw_agent, quotas),
            "tier": if kind == "review" { "fast" } else { "balanced" },
            "status": "idle",
            "avatarColor": color,
            "departmentId": dept_id,
            "ownerMasterId": master_id,
            "lifecycle": "active",
            "reportsToAgentId": master_id,
            "createdAt": now_iso(),
        }));
        seen_subs.push(agent_lower);
    }

    RealOrg { agents, departments, comm_channels }
}

/// Resolves `step.assignedAgentId` / `step.agent` to an agent id, preferring agents that belong
/// to `preferred_master_id`; falls back to that master (or the first master).
fn resolve_assignee_for_step(state: &Value, step: &Value, preferred_master_id: Option<&str>) -> String {
    let agents = state.arr("agents");
    if let Some(id) = step.opt_s("assignedAgentId") {
        if agents.iter().any(|a| id_eq(a, "id", id)) {
            return id.to_string();
        }
    }
    if let Some(raw) = step.opt_s("agent") {
        let q = raw.trim().to_lowercase();
        let named = |a: &&Value| a.s("name").to_lowercase() == q || a.s("id").to_lowercase() == q;
        let scoped = agents.iter().find(|a| {
            named(a)
                && match preferred_master_id {
                    None => true,
                    Some(pref) => {
                        id_eq(a, "id", pref)
                            || id_eq(a, "ownerMasterId", pref)
                            || id_eq(a, "reportsToAgentId", pref)
                    }
                }
        });
        if let Some(hit) = scoped.or_else(|| agents.iter().find(named)) {
            return hit.s("id").to_string();
        }
    }
    preferred_master_id
        .and_then(|pref| agents.iter().find(|a| id_eq(a, "id", pref)))
        .or_else(|| agents.iter().find(|a| a.s("role") == "master"))
        .or_else(|| agents.first())
        .and_then(|a| a.opt_s("id"))
        .unwrap_or(FALLBACK_MASTER_ID)
        .to_string()
}

/// The auto-discovered track of the session that is now submitting its own plan, if any:
/// not superseded, still `autoSynced`, and bound to `session_id` directly or via its owner master.
fn find_adoptable_track(state: &Value, session_id: &str) -> Option<usize> {
    let agents = state.arr("agents");
    state.arr("tracks").iter().position(|tr| {
        if tr.s("status") == "superseded" || !tr.t("autoSynced") {
            return false;
        }
        if id_eq(tr, "sessionId", session_id) {
            return true;
        }
        tr.opt_s("ownerAgentId")
            .and_then(|owner| agents.iter().find(|a| id_eq(a, "id", owner)))
            .map(|owner| owner.s("role") == "master" && id_eq(owner, "sessionId", session_id))
            .unwrap_or(false)
    })
}

/// Display name for a master called `incoming` when other masters (all but `skip`) already
/// carry that name: `name · <folder>` when the cwd tells them apart, else `name #N`.
fn disambiguated_master_name(
    agents: &[Value],
    skip: Option<usize>,
    incoming: &str,
    cwd: Option<&str>,
) -> String {
    let inc_lower = incoming.to_lowercase();
    let same_name_count = agents
        .iter()
        .enumerate()
        .filter(|(i, a)| {
            Some(*i) != skip
                && a.s("role") == "master"
                && a.s("name").to_lowercase().starts_with(&inc_lower)
        })
        .count();
    if same_name_count == 0 {
        return incoming.to_string();
    }
    let folder_tag = cwd
        .and_then(|c| c.split(['/', '\\']).filter(|part| !part.is_empty()).last())
        .unwrap_or("");
    if !folder_tag.is_empty() && !incoming.contains(folder_tag) {
        format!("{incoming} · {folder_tag}")
    } else {
        format!("{incoming} #{}", same_name_count + 1)
    }
}

/// Reopens or creates the sub-agent `name` under `master_id` (`ensureSubForMaster`).
fn ensure_sub_for_master(
    state: &mut Value,
    master_id: &str,
    master_name: &str,
    quotas: &[Value],
    name: &str,
    dept_hint: Option<&str>,
    title_hint: Option<&Value>,
    model_hint: Option<&Value>,
) {
    let name_lower = name.to_lowercase();
    if let Some(existing) = state.arr_mut("agents").iter_mut().find(|a| {
        a.s("role") == "sub"
            && a.s("name").to_lowercase() == name_lower
            && (id_eq(a, "ownerMasterId", master_id) || id_eq(a, "reportsToAgentId", master_id))
    }) {
        existing.set("lifecycle", "active");
        return;
    }

    let hint = dept_hint.unwrap_or("");
    let is_review = hint == "review" || matches("(?i)审|review|qa", hint);
    let dept_name = match hint {
        "review" => crate::util::tr("复审验收", "Review"),
        "execution" => crate::util::tr("执行协作", "Execution"),
        "" => crate::util::tr("协作执行", "Execution"),
        other => other,
    };
    let dept_idx = match state.arr("departments").iter().position(|d| id_eq(d, "name", dept_name)) {
        Some(i) => i,
        None => {
            let dept_id = uid("dept");
            state.arr_mut("departments").push(json!({
                "id": dept_id,
                "name": dept_name,
                "kind": if is_review { "review" } else { "execution" },
                "color": if is_review { "#f59e0b" } else { "#10b981" },
                "description": crate::trf!("{dept_name}（由 {master_name} 实时调度）", "{dept_name} (dispatched live by {master_name})"),
            }));
            state.arr_mut("commChannels").push(master_channel(master_id, &dept_id));
            state.arr("departments").len() - 1
        }
    };
    let (dept_id, dept_color) = {
        let dept = &state.arr("departments")[dept_idx];
        (dept.get("id").cloned(), dept.get("color").cloned())
    };

    let agent_id = uid("agent");
    let default_title = if is_review { crate::util::tr("协作成员 · 复审", "Member · review") } else { crate::util::tr("协作成员 · 执行", "Member · execution") };
    let agent = Obj::new()
        .put("id", agent_id.clone())
        .put("name", name)
        .put("role", "sub")
        .put("title", title_hint.filter(|v| truthy(v)).cloned().unwrap_or_else(|| Value::from(default_title)))
        .put(
            "model",
            model_hint
                .filter(|v| truthy(v))
                .cloned()
                .unwrap_or_else(|| Value::from(infer_model_for_client(name, quotas))),
        )
        .put("tier", if is_review { "fast" } else { "balanced" })
        .put("status", "idle")
        .opt("avatarColor", dept_color)
        .opt("departmentId", dept_id)
        .put("ownerMasterId", master_id)
        .put("lifecycle", "active")
        .put("reportsToAgentId", master_id)
        .put("createdAt", now_iso())
        .done();
    let dept = &mut state.arr_mut("departments")[dept_idx];
    if !dept.t("leadAgentId") {
        dept.set("leadAgentId", agent_id);
    }
    state.arr_mut("agents").push(agent);
}

/// Payload: `{ planTitle, steps[], planSummary, projectName, sourceClient, master, org,
/// sessionKey, sessionId, cwd, replaceWorkspace }`.
/// Returns `{ projectName, track, tasks, boardUrl }`.
pub fn quick_start_plan(store: &mut Store, payload: &Value) -> R {
    let payload = &default_object(payload);
    if !payload.is_object() {
        return Err(crate::util::tr("quickStartPlan 载荷必须为 JSON 对象", "quickStartPlan payload must be a JSON object").to_string());
    }
    let plan_title = payload.s("planTitle").trim().to_string();
    if plan_title.is_empty() {
        return Err(crate::util::tr("planTitle 不能为空", "planTitle can't be empty").to_string());
    }
    let steps = payload.arr("steps");
    if steps.is_empty() {
        return Err(crate::util::tr("steps 必须为非空数组", "steps must be a non-empty array").to_string());
    }
    // Checked before anything is touched (the JS threw half-way through building the plan).
    for (idx, step) in steps.iter().enumerate() {
        if trimmed(step, "title").is_none() {
            return Err(crate::trf!("steps[{idx}].title 不能为空", "steps[{idx}].title can't be empty"));
        }
    }

    let seed = create_seed_state();
    let session_key = trimmed(payload, "sessionKey");
    let session_id = trimmed(payload, "sessionId");
    let cwd = trimmed(payload, "cwd");
    let explicit_replace = payload.at("replaceWorkspace").as_bool();
    let plan_summary = trimmed(payload, "planSummary");
    let source_client: Option<String> =
        payload.get("sourceClient").filter(|v| truthy(v)).map(|v| js_str(Some(v)));

    // A session that the board already auto-discovered keeps its track: the submitted plan is
    // adopted onto it instead of opening a second main thread for the same conversation.
    let adopt_idx: Option<usize> = if explicit_replace == Some(true) {
        None
    } else {
        session_id.as_deref().and_then(|sid| find_adoptable_track(&store.state, sid))
    };

    // Smart multi-thread protection: never wipe another active session's concurrent main thread
    // unless replaceWorkspace: true is explicitly requested.
    let has_other_active_session_track = session_key.as_deref().is_some_and(|key| {
        store.state.arr("tracks").iter().any(|tr| {
            matches!(tr.s("status"), "running" | "needs_input" | "pending")
                && tr.opt_s("sessionKey").is_some_and(|k| k != key)
        })
    });
    let replace = explicit_replace
        .unwrap_or(!has_other_active_session_track && adopt_idx.is_none());

    let project_name = trimmed(payload, "projectName").unwrap_or_else(|| {
        if replace {
            plan_title.clone()
        } else {
            or_str(&store.state, "projectName", &plan_title)
        }
    });

    let model_quotas: Vec<Value> = if store.state.arr("modelQuotas").is_empty() {
        seed.arr("modelQuotas").to_vec()
    } else {
        store.state.arr("modelQuotas").to_vec()
    };
    let llm_config = if store.state.t("llmConfig") {
        store.state.at("llmConfig").clone()
    } else {
        seed.at("llmConfig").clone()
    };

    let master_id: String;
    let master_name: String;

    if replace {
        let mut org = build_real_org_for_plan(payload, &model_quotas);
        {
            let master = &mut org.agents[0];
            if let Some(key) = &session_key {
                master.set("sessionKey", key.clone());
            }
            if let Some(sid) = &session_id {
                master.set("sessionId", sid.clone());
            }
            if let Some(dir) = &cwd {
                master.set("cwd", dir.clone());
            }
            master_id = master.s("id").to_string();
            master_name = master.s("name").to_string();
        }

        let prev = &store.state;
        if prev.t("quotaBalanceEnabled") {
            let routing = crate::router::recommend_sub_agent_routing(prev, "medium");
            if let Some(model) = routing.at("recommended").get("model").filter(|m| truthy(m)) {
                for agent in org.agents.iter_mut().filter(|a| a.s("role") == "sub") {
                    agent.set("model", model.clone());
                }
            }
        }

        store.state = Obj::new()
            .put("projectName", project_name.clone())
            .put("quotaBalanceEnabled", prev.t("quotaBalanceEnabled"))
            .put(
                "harnessSession",
                if prev.t("harnessSession") { prev.at("harnessSession").clone() } else { Value::Null },
            )
            .put("harnessSessions", prev.arr("harnessSessions").to_vec())
            .put(
                "taskDurations",
                if prev.t("taskDurations") {
                    prev.at("taskDurations").clone()
                } else {
                    Value::Object(Map::new())
                },
            )
            .put("agentMessages", prev.arr("agentMessages").to_vec())
            .put("llmConfig", llm_config)
            .put("modelQuotas", model_quotas)
            .put("agents", org.agents)
            .put("departments", org.departments)
            .put("commChannels", org.comm_channels)
            .put("milestones", json!([]))
            .put("epics", json!([]))
            .put("tracks", json!([]))
            .put("tasks", json!([]))
            .put("revisions", json!([]))
            .put("masterMessages", json!([]))
            .put("notifications", json!([]))
            .done();
    } else {
        let state = &mut store.state;
        state.arr_mut("agents");
        state.arr_mut("departments");
        state.arr_mut("commChannels");

        let spec = payload.at("master");
        let named = trimmed(spec, "name").or_else(|| trimmed(payload, "sourceClient"));
        let incoming_name = named.clone().unwrap_or_else(|| {
            state
                .arr("agents")
                .iter()
                .find(|a| a.s("role") == "master")
                .and_then(|a| a.opt_s("name"))
                .unwrap_or(crate::util::tr("主控 Agent", "Main agent"))
                .to_string()
        });
        let spec_model = trimmed(spec, "model");
        let inc_lower = incoming_name.to_lowercase();
        // Same client, possibly disambiguated ("Claude Code · repo", "Claude Code #2").
        let name_matches = |a: &Value| {
            let an = a.s("name").to_lowercase();
            an == inc_lower
                || an.starts_with(&format!("{inc_lower} ·"))
                || an.starts_with(&format!("{inc_lower} #"))
        };
        let is_master = |a: &Value| a.s("role") == "master";

        let adopt_owner_idx = adopt_idx.and_then(|ti| {
            let owner = state.arr("tracks")[ti].s("ownerAgentId");
            state.arr("agents").iter().position(|a| !owner.is_empty() && id_eq(a, "id", owner))
        });

        // Match the master by (sessionKey / sessionId + client name) first so two windows of the
        // same client get separate masters, and a different client always gets its own.
        let agents = state.arr("agents");
        let found: Option<usize> = adopt_owner_idx
            .or_else(|| {
                session_key.as_deref().and_then(|key| {
                    agents
                        .iter()
                        .position(|a| is_master(a) && id_eq(a, "sessionKey", key) && name_matches(a))
                })
            })
            .or_else(|| {
                session_id.as_deref().and_then(|sid| {
                    agents
                        .iter()
                        .position(|a| is_master(a) && id_eq(a, "sessionId", sid) && name_matches(a))
                })
            })
            .or_else(|| {
                agents.iter().position(|a| {
                    is_master(a)
                        && (session_key.is_none() || !a.t("sessionKey"))
                        && name_matches(a)
                })
            });

        match found {
            Some(mi) if adopt_owner_idx == Some(mi) => {
                // The auto-discovered master becomes the plan's master: keep its id, take the
                // name / model the agent reports, and stop auto-sync from overwriting them.
                let new_name = named.as_ref().filter(|_| !name_matches(&agents[mi])).map(|desired| {
                    let dir = cwd.as_deref().or_else(|| agents[mi].opt_s("cwd"));
                    disambiguated_master_name(agents, Some(mi), desired, dir)
                });
                let master = &mut state.arr_mut("agents")[mi];
                if let Some(name) = new_name {
                    master.set("name", name);
                }
                if let Some(model) = &spec_model {
                    master.set("model", model.clone());
                }
                if let Some(key) = &session_key {
                    if master.opt_s("sessionKey").map_or(true, |k| k.starts_with("auto:")) {
                        master.set("sessionKey", key.clone());
                    }
                }
                if let Some(sid) = session_id.as_ref().filter(|_| !master.t("sessionId")) {
                    master.set("sessionId", sid.clone());
                }
                if let Some(dir) = cwd.as_ref().filter(|_| !master.t("cwd")) {
                    master.set("cwd", dir.clone());
                }
                if master.get("autoSynced").is_some() {
                    master.set("autoSynced", false);
                }
                master_id = master.s("id").to_string();
                master_name = master.s("name").to_string();
            }
            Some(mi) => {
                let master = &mut state.arr_mut("agents")[mi];
                if let Some(model) = &spec_model {
                    master.set("model", model.clone());
                }
                if let Some(key) = session_key.as_ref().filter(|_| !master.t("sessionKey")) {
                    master.set("sessionKey", key.clone());
                }
                if let Some(sid) = session_id.as_ref().filter(|_| !master.t("sessionId")) {
                    master.set("sessionId", sid.clone());
                }
                if let Some(dir) = cwd.as_ref().filter(|_| !master.t("cwd")) {
                    master.set("cwd", dir.clone());
                }
                master_id = master.s("id").to_string();
                master_name = master.s("name").to_string();
            }
            None => {
                let master_count = agents.iter().filter(|a| is_master(a)).count();
                let display_name =
                    disambiguated_master_name(agents, None, &incoming_name, cwd.as_deref());
                let base_id = make_master_id(&display_name);
                let unique_id = if agents.iter().any(|a| id_eq(a, "id", &base_id)) {
                    uid("agent-master")
                } else {
                    base_id
                };
                let master = Obj::new()
                    .put("id", unique_id.clone())
                    .put("name", display_name.clone())
                    .put("role", "master")
                    .put(
                        "title",
                        trimmed(spec, "title").unwrap_or_else(|| crate::util::tr("主控 · 规划与调度", "Main · planning & dispatch").to_string()),
                    )
                    .put(
                        "model",
                        spec_model
                            .clone()
                            .unwrap_or_else(|| infer_model_for_client(&incoming_name, &model_quotas)),
                    )
                    .put("tier", "flagship")
                    .put("status", "planning")
                    .put("avatarColor", MASTER_COLORS[master_count % MASTER_COLORS.len()])
                    .opt("sessionKey", session_key.clone())
                    .opt("sessionId", session_id.clone())
                    .opt("cwd", cwd.clone())
                    .put("createdAt", now_iso())
                    .done();
                state.arr_mut("agents").push(master);
                master_id = unique_id;
                master_name = display_name;
            }
        }
        let master_lower = master_name.to_lowercase();

        // Sub-agents requested for this task segment.
        let mut requested: Vec<String> = Vec::new();
        for dept in payload.arr("org") {
            for agent in dept.arr("agents") {
                if let Some(name) = trimmed(agent, "name") {
                    requested.push(name.to_lowercase());
                }
            }
        }
        for step in steps {
            if let Some(name) = trimmed(step, "agent") {
                let lower = name.to_lowercase();
                if !is_master_alias(&lower, &master_lower) {
                    requested.push(lower);
                }
            }
        }

        // Close this master's idle sub-agents that the new segment does not use.
        let running_agents: Vec<String> = state
            .arr("tasks")
            .iter()
            .filter(|t| t.s("status") == "running")
            .map(|t| t.s("assignedAgentId").to_string())
            .collect();
        for agent in state.arr_mut("agents") {
            if agent.s("role") == "sub"
                && (id_eq(agent, "ownerMasterId", &master_id)
                    || id_eq(agent, "reportsToAgentId", &master_id))
                && !running_agents.iter().any(|id| id == agent.s("id"))
                && !requested.contains(&agent.s("name").to_lowercase())
            {
                agent.set("lifecycle", "closed");
            }
        }

        // Reopen or create the sub-agents this segment needs.
        for dept in payload.arr("org") {
            let hint = dept.opt_s("dept").or_else(|| dept.opt_s("kind"));
            for agent in dept.arr("agents") {
                if let Some(name) = trimmed(agent, "name") {
                    ensure_sub_for_master(
                        state,
                        &master_id,
                        &master_name,
                        &model_quotas,
                        &name,
                        hint,
                        agent.get("title"),
                        agent.get("model"),
                    );
                }
            }
        }
        for step in steps {
            if let Some(name) = trimmed(step, "agent") {
                if !is_master_alias(&name.to_lowercase(), &master_lower) {
                    ensure_sub_for_master(
                        state,
                        &master_id,
                        &master_name,
                        &model_quotas,
                        &name,
                        step.opt_s("dept"),
                        None,
                        None,
                    );
                }
            }
        }

        state.set("projectName", project_name.clone());
    }

    let state = &mut store.state;
    let matched_live_session: Option<Value> = {
        let sessions = state.arr("harnessSessions");
        session_id
            .as_deref()
            .and_then(|sid| sessions.iter().find(|s| id_eq(s, "sessionId", sid)))
            .or_else(|| cwd.as_deref().and_then(|dir| sessions.iter().find(|s| id_eq(s, "cwd", dir))))
            .cloned()
    };
    let description = plan_summary.clone().unwrap_or_else(|| match &source_client {
        Some(client) => crate::trf!("来源：{client}", "From {client}"),
        None => plan_title.clone(),
    });
    let creation_log = json!({
        "id": uid("log"),
        "timestamp": now_iso(),
        "author": match &source_client {
            Some(client) => format!("{client} (MCP)"),
            None if master_name.is_empty() => crate::util::tr("主控", "Main").to_string(),
            None => master_name.clone(),
        },
        "message": crate::trf!("创建计划「{plan_title}」，共 {} 个子任务", "Created plan \"{plan_title}\" with {} steps", steps.len()),
    });

    // `replace` rebuilt the workspace, so an adoptable track can only survive the other branch.
    let track_id: String = match adopt_idx.filter(|_| !replace) {
        Some(ti) => {
            let id = state.arr("tracks")[ti].s("id").to_string();
            state.arr_mut("tasks").retain(|t| !id_eq(t, "trackId", &id));
            let track = &mut state.arr_mut("tracks")[ti];
            track.set("title", plan_title.clone());
            track.set("description", description);
            track.set("status", "running");
            track.set("ownerAgentId", master_id.clone());
            track.set("autoSynced", false);
            if let Some(key) = &session_key {
                track.set("sessionKey", key.clone());
            }
            if let Some(sid) = session_id.as_ref().filter(|_| !track.t("sessionId")) {
                track.set("sessionId", sid.clone());
            }
            if let Some(dir) = cwd.as_ref().filter(|_| !track.t("cwd")) {
                track.set("cwd", dir.clone());
            }
            if let Some(session) = matched_live_session {
                track.set("harnessSession", session);
            }
            track.set("updatedAt", now_iso());
            track.arr_mut("logs").push(creation_log);
            id
        }
        None => {
            let next_ms_order = state.arr("milestones").len() + 1;
            let ms_id = uid("ms");
            let milestone = json!({
                "id": ms_id,
                "code": format!("M{next_ms_order}"),
                "title": plan_title,
                "summary": plan_summary.clone().unwrap_or_else(|| match &source_client {
                    Some(client) => crate::trf!("由 {client} 通过 MCP 实时同步", "Synced live by {client} over MCP"),
                    None => crate::util::tr("通过 MCP 实时同步的工程计划", "Plan synced live over MCP").to_string(),
                }),
                "order": next_ms_order,
            });
            state.arr_mut("milestones").push(milestone);

            let epic_id = uid("epic");
            let epic = json!({
                "id": epic_id,
                "milestoneId": ms_id,
                "code": format!("E{next_ms_order}.1"),
                "title": plan_title,
                "goal": plan_summary
                    .clone()
                    .unwrap_or_else(|| crate::trf!("共拆解 {} 个执行步骤", "{} steps", steps.len())),
                "ownerAgentId": master_id,
                "order": 1,
            });
            state.arr_mut("epics").push(epic);

            let id = uid("track");
            let track = Obj::new()
                .put("id", id.clone())
                .put("epicId", epic_id)
                .put("code", format!("T{}", state.arr("tracks").len() + 1))
                .put("version", 1)
                .put("status", "running")
                .put("title", plan_title.clone())
                .put("description", description)
                .put("ownerAgentId", master_id.clone())
                .opt("sessionKey", session_key.clone())
                .opt("sessionId", session_id.clone())
                .opt("cwd", cwd.clone())
                .opt("harnessSession", matched_live_session)
                .put("createdAt", now_iso())
                .put("updatedAt", now_iso())
                .put("logs", vec![creation_log])
                .done();
            state.arr_mut("tracks").push(track);
            id
        }
    };

    let mut created_task_ids: Vec<String> = Vec::new();
    for (idx, step) in steps.iter().enumerate() {
        let title = trimmed(step, "title").unwrap_or_default();
        let status = match step.s("status") {
            s if ALLOWED_TASK_STATUSES.contains(&s) => s,
            _ if idx == 0 => "running",
            _ => "pending",
        };
        let progress = match step.at("progress").as_f64().filter(|f| f.is_finite()) {
            Some(p) => clamp_pct(p),
            None => match status {
                "done" => 100.0,
                "running" => 10.0,
                _ => 0.0,
            },
        };
        let task_id = uid("task");
        let task = Obj::new()
            .put("id", task_id.clone())
            .put("trackId", track_id.clone())
            .put("title", title.clone())
            .put(
                "detail",
                match step.get("detail") {
                    Some(Value::String(d)) => d.trim().to_string(),
                    _ => title,
                },
            )
            .put("assignedAgentId", resolve_assignee_for_step(state, step, Some(&master_id)))
            .put("status", status)
            .put("progress", num(progress))
            .put("order", idx + 1)
            .opt("startedAt", (status == "running").then(now_iso))
            .put("createdAt", now_iso())
            .put("updatedAt", now_iso())
            .done();
        state.arr_mut("tasks").push(task);
        created_task_ids.push(task_id);
    }

    recompute_track_status(state, &track_id);

    for agent in state.arr_mut("agents") {
        if agent.s("role") == "sub"
            && id_eq(agent, "ownerMasterId", &master_id)
            && agent.s("lifecycle") != "closed"
        {
            agent.set("lastActiveTrackId", track_id.clone());
        }
    }

    let track_code = state
        .arr("tracks")
        .iter()
        .find(|t| id_eq(t, "id", &track_id))
        .map(|t| tpl(t, "code"))
        .unwrap_or_default();
    let source_tag = source_client.as_ref().map(|c| format!("[{c}] ")).unwrap_or_default();
    store.push_master_message(json!({
        "role": "master",
        "kind": "report",
        "content": crate::trf!(
            "{source_tag}已同步工程计划「{plan_title}」（{} 个步骤），当前主线 {track_code} v1 正在实时跟踪进度。",
            "{source_tag}Synced plan \"{plan_title}\" ({} steps); tracking {track_code} v1 live.",
            created_task_ids.len()
        ),
        "relatedTrackId": track_id,
    }));

    store.sync_agent_statuses();
    store.broadcast_state();

    let state = &store.state;
    let track = state.arr("tracks").iter().find(|t| id_eq(t, "id", &track_id)).cloned();
    let tasks: Vec<Value> = state
        .arr("tasks")
        .iter()
        .filter(|t| created_task_ids.iter().any(|id| id_eq(t, "id", id)))
        .cloned()
        .collect();
    Ok(json!({
        "projectName": state.at("projectName"),
        "track": track.unwrap_or(Value::Null),
        "tasks": tasks,
        "boardUrl": board_url(),
    }))
}

/// Payload: `{ title, detail, status, progress, agent, assignedAgentId }`. Returns `{ task, track }`.
pub fn add_task_to_track(store: &mut Store, track_id: &str, payload: &Value) -> R {
    let payload = &default_object(payload);
    if !payload.is_object() {
        return Err(crate::util::tr("addTaskToTrack 载荷必须为 JSON 对象", "addTaskToTrack payload must be a JSON object").to_string());
    }
    let state = &mut store.state;
    let track_idx = state
        .arr("tracks")
        .iter()
        .position(|t| id_eq(t, "id", track_id))
        .ok_or_else(|| crate::trf!("未找到条线: {track_id}", "Track not found: {track_id}"))?;
    let title = payload.s("title").trim().to_string();
    if title.is_empty() {
        return Err(crate::util::tr("title 不能为空", "title can't be empty").to_string());
    }

    let max_order = state
        .arr("tasks")
        .iter()
        .filter(|t| id_eq(t, "trackId", track_id))
        .map(|t| t.n("order"))
        .fold(0.0, f64::max);
    let status = match payload.s("status") {
        s if ALLOWED_TASK_STATUSES.contains(&s) => s,
        _ => "pending",
    };
    let progress = match payload.at("progress").as_f64().filter(|f| f.is_finite()) {
        Some(p) => clamp_pct(p),
        None if status == "done" => 100.0,
        None => 0.0,
    };
    let assignee = resolve_assignee_for_step(state, payload, None);

    let task = json!({
        "id": uid("task"),
        "trackId": track_id,
        "title": title,
        "detail": trimmed(payload, "detail").unwrap_or_else(|| title.clone()),
        "assignedAgentId": assignee,
        "status": status,
        "progress": num(progress),
        "order": num(max_order + 1.0),
        "createdAt": now_iso(),
        "updatedAt": now_iso(),
    });
    state.arr_mut("tasks").push(task.clone());

    recompute_track_status(state, track_id);
    if let Some(sub) = state
        .arr_mut("agents")
        .iter_mut()
        .find(|a| id_eq(a, "id", &assignee) && a.s("role") == "sub")
    {
        sub.set("lifecycle", "active");
        sub.set("lastActiveTrackId", track_id);
    }
    store.sync_agent_statuses();
    store.broadcast_state();
    Ok(json!({ "task": task, "track": store.state.arr("tracks")[track_idx] }))
}
