//! Master chat: decision replies, the requirements-alignment gate, feature-plan creation
//! (optionally through an OpenAI-compatible endpoint) and the status-report fallback.
//!
//! Everything here that can block (LLM HTTP call, `claude --resume`, bus wake-ups) runs with
//! the store lock released; state is re-read after the lock is taken again.

use super::tracks::{fork_track, respond_to_track};
use super::{
    find_master, id_eq, js_round, js_str, last_two_messages, lock, num_str, or_str,
    pick_agent_for_tier, sorted_task_idxs, tpl, Obj, R, TIERS,
};
use crate::store::{merge_into, Shared, Store};
use crate::util::{now_iso, num, take_chars, to_num, truthy, uid, V};
use regex::Regex;
use serde_json::{json, Value};
use std::time::Duration;

fn re(pattern: &str) -> Result<Regex, String> {
    Regex::new(pattern).map_err(|e| e.to_string())
}

const RATE_LIMIT_HEADERS: [&str; 6] = [
    "anthropic-ratelimit-tokens-remaining",
    "x-ratelimit-remaining-tokens",
    "anthropic-ratelimit-tokens-limit",
    "x-ratelimit-limit-tokens",
    "anthropic-ratelimit-tokens-reset",
    "x-ratelimit-reset-tokens",
];

/// Records the provider's own rate-limit numbers as the quota of `model_name`.
/// `headers` is an object of lower-case header name to value (absent or `null` = not sent).
pub fn capture_provider_rate_limit_headers(
    store: &mut Store,
    model_name: &str,
    headers: &Value,
) -> bool {
    if model_name.is_empty() || !headers.is_object() {
        return false;
    }
    // `a ?? b`
    let pick = |a: &str, b: &str| -> Value {
        let first = headers.at(a);
        if first.is_null() { headers.at(b).clone() } else { first.clone() }
    };
    let rem_raw = pick(RATE_LIMIT_HEADERS[0], RATE_LIMIT_HEADERS[1]);
    let limit_raw = pick(RATE_LIMIT_HEADERS[2], RATE_LIMIT_HEADERS[3]);
    let reset_raw = pick(RATE_LIMIT_HEADERS[4], RATE_LIMIT_HEADERS[5]);

    let rem = to_num(&rem_raw);
    let limit = to_num(&limit_raw);
    if !rem.is_finite() || !limit.is_finite() || limit <= 0.0 {
        return false;
    }

    let remaining_pct = js_round(rem / limit * 100.0).min(100.0).max(0.0);
    let next_entry = json!({
        "model": model_name,
        "provider": crate::util::tr("API 供应商实返", "Reported by API provider"),
        "quotaKind": "provider",
        "remainingPct": num(remaining_pct),
        "remainingLabel": format!(
            "{}K / {}K tok",
            num_str(js_round(rem / 1000.0)),
            num_str(js_round(limit / 1000.0))
        ),
        "resetLabel": if truthy(&reset_raw) {
            js_str(Some(&reset_raw))
        } else {
            crate::util::tr("按供应商窗口重置", "Resets on the provider's window").to_string()
        },
        "usageLastHourTokens": 0,
        "usageLastHourCalls": 0,
        "hourlyBuckets": [0, 0, 0, 0, 0, 0],
        "source": "provider-header",
    });

    let quotas = store.state.arr_mut("modelQuotas");
    match quotas.iter_mut().find(|q| id_eq(q, "model", model_name)) {
        Some(existing) => {
            let tokens = existing.get("usageLastHourTokens").filter(|v| truthy(v)).cloned();
            let calls = existing.get("usageLastHourCalls").filter(|v| truthy(v)).cloned();
            let buckets = existing.get("hourlyBuckets").filter(|v| truthy(v)).cloned();
            merge_into(existing, &next_entry);
            existing.set("usageLastHourTokens", tokens.unwrap_or_else(|| json!(0)));
            existing.set("usageLastHourCalls", calls.unwrap_or_else(|| json!(0)));
            if let Some(b) = buckets {
                existing.set("hourlyBuckets", b);
            }
        }
        None => quotas.insert(0, next_entry),
    }
    true
}

/// Calls the configured OpenAI-compatible endpoint. Returns the parsed plan (or why it failed)
/// plus the model name and rate-limit headers of any 2xx response. Blocking: no lock held.
fn generate_plan_via_llm(
    llm_config: &Value,
    prompt: &str,
    agents: &[Value],
) -> (Result<Value, String>, Option<(String, Value)>) {
    let Some(base_url) = llm_config.get("baseUrl").and_then(Value::as_str) else {
        return (Err("LLM baseUrl missing".to_string()), None);
    };
    let endpoint = format!("{}/chat/completions", base_url.trim_end_matches('/'));
    let sub_list = agents
        .iter()
        .filter(|a| a.s("role") == "sub")
        .map(|a| {
            format!(
                "{}({}, tier={}, model={})",
                tpl(a, "name"),
                tpl(a, "title"),
                tpl(a, "tier"),
                tpl(a, "model")
            )
        })
        .collect::<Vec<_>>()
        .join("; ");

    let system_prompt = format!(
        r#"你是主控架构师 Agent。请把用户的产品需求拆解为一个大计划(Epic)、一条初始执行条线(Track)以及 3-4 个小计划(Tasks)。
可用 Sub-Agent: {sub_list}
请严格返回纯 JSON（不要 markdown 代码块），格式如下：
{{
  "epicTitle": "简短大计划标题",
  "epicGoal": "一句话目标",
  "trackTitle": "方案 v1：...",
  "trackDescription": "技术路线说明",
  "tasks": [
    {{ "title": "小计划标题", "detail": "具体交付内容", "tier": "flagship|balanced|fast" }}
  ]
}}"#
    );

    let model_name = or_str(llm_config.at("models"), "flagship", "gpt-4o");
    let body = json!({
        "model": model_name,
        "temperature": 0.3,
        "messages": [
            { "role": "system", "content": system_prompt },
            { "role": "user", "content": prompt },
        ],
    });

    let response = ureq::post(&endpoint)
        // Node's fetch gives up after 300s without headers/body; keep the same ceiling.
        .timeout(Duration::from_secs(300))
        .set("Content-Type", "application/json")
        .set("Authorization", &format!("Bearer {}", tpl(llm_config, "apiKey")))
        .send_json(body);
    let response = match response {
        Ok(r) if (200..300).contains(&r.status()) => r,
        Ok(r) => return (Err(format!("LLM HTTP {}", r.status())), None),
        Err(ureq::Error::Status(code, _)) => return (Err(format!("LLM HTTP {code}")), None),
        Err(e) => return (Err(e.to_string()), None),
    };

    let mut headers = Obj::new();
    for name in RATE_LIMIT_HEADERS {
        headers = headers.opt(name, response.header(name).map(str::to_string));
    }
    let captured = Some((model_name, headers.done()));

    let parsed = (|| -> Result<Value, String> {
        let data: Value = response.into_json().map_err(|e| e.to_string())?;
        let content = data
            .at("choices")
            .get(0)
            .map(|c| c.at("message").at("content"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let no_open = re(r"(?i)^```json\s*")?.replace(&content, "").to_string();
        let cleaned = re(r"(?i)```$")?.replace(&no_open, "").trim().to_string();
        serde_json::from_str::<Value>(&cleaned).map_err(|e| e.to_string())
    })();
    (parsed, captured)
}

fn build_local_feature_plan(prompt: &str) -> Value {
    let p = prompt.trim();
    let short_title = format!(
        "{}{}",
        take_chars(p, 26),
        if p.chars().count() > 26 { "…" } else { "" }
    );
    json!({
        "epicTitle": if short_title.is_empty() { crate::util::tr("新功能模块规划", "New feature plan").to_string() } else { short_title.clone() },
        "epicGoal": crate::trf!("围绕「{p}」完成设计、前后端联调与自动化验证", "Design, wire up and test \"{p}\" end to end"),
        "trackTitle": crate::trf!("方案 v1：{short_title} 标准实现路线", "Plan v1: {short_title}, standard approach"),
        "trackDescription": crate::trf!(
            "主控 Atlas 基于需求「{p}」拆解的初始执行条线，按架构设计 → 核心实现 → 前端集成 → 回归验证推进。",
            "First track the main agent broke out of \"{p}\": design → core build → UI integration → regression checks."
        ),
        "tasks": [
            {
                "title": crate::util::tr("核心数据模型与接口契约设计", "Design the data model and API contract"),
                "detail": crate::trf!("梳理「{short_title}」的实体关系、边界条件与 API Schema", "Map out entities, edge cases and the API schema for \"{short_title}\""),
                "tier": "balanced",
            },
            {
                "title": crate::util::tr("服务端核心逻辑与状态流转实现", "Build the server logic and state flow"),
                "detail": crate::util::tr("完成业务服务层编码、异常兜底与关键日志埋点", "Write the service layer, error handling and key logging"),
                "tier": "balanced",
            },
            {
                "title": crate::util::tr("交互界面联调与状态反馈接入", "Wire up the UI and status feedback"),
                "detail": crate::util::tr("接入接口数据、加载态/错误态提示与响应式布局", "Hook up API data, loading/error states and responsive layout"),
                "tier": "balanced",
            },
            {
                "title": crate::util::tr("边界用例测试与文档更新", "Edge-case tests and docs"),
                "detail": crate::util::tr("补充单元/冒烟测试并更新接口说明文档", "Add unit/smoke tests and update the API docs"),
                "tier": "fast",
            },
        ],
    })
}

/// `createFeaturePlan` as far as the chat still needs it (no milestone picker, no auto-spawn).
/// Returns `{ epic, track, usedLLM }`.
pub(crate) fn create_feature_plan(shared: &Shared, prompt: &str) -> R {
    let clean = prompt.trim();
    if clean.is_empty() {
        return Err(crate::util::tr("请输入功能需求描述", "Describe the feature you want").to_string());
    }

    let (llm_config, agents) = {
        let guard = lock(shared);
        (guard.state.at("llmConfig").clone(), guard.state.arr("agents").to_vec())
    };

    let mut plan: Option<Value> = None;
    let mut used_llm = false;
    if llm_config.t("enabled") && llm_config.t("apiKey") {
        let (result, captured) = generate_plan_via_llm(&llm_config, clean, &agents);
        if let Some((model_name, headers)) = captured {
            let mut guard = lock(shared);
            capture_provider_rate_limit_headers(&mut guard, &model_name, &headers);
        }
        if let Ok(p) = result {
            plan = Some(p);
            used_llm = true;
        }
    }
    let plan = plan.unwrap_or_else(|| build_local_feature_plan(clean));

    let mut guard = lock(shared);
    let store: &mut Store = &mut guard;
    let master = find_master(&store.state);
    let master_id = master.at("id").clone();

    // The JS relied on a seeded milestone; a clean workspace gets one made for the plan.
    if store.state.arr("milestones").is_empty() {
        let milestone = Obj::new()
            .put("id", uid("ms"))
            .put("code", "M1")
            .put("title", or_str(&plan, "epicTitle", crate::util::tr("新功能模块规划", "New feature plan")))
            .opt("summary", plan.get("epicGoal").cloned())
            .put("order", 1)
            .done();
        store.state.arr_mut("milestones").push(milestone);
    }
    let milestone = store.state.arr("milestones")[0].clone();
    let milestone_id = milestone.at("id").clone();

    let epic_count = store
        .state
        .arr("epics")
        .iter()
        .filter(|e| e.get("milestoneId") == milestone.get("id"))
        .count();
    let epic_id = uid("epic");
    let epic_code = format!("E{}.{}", tpl(&milestone, "order"), epic_count + 1);
    let new_epic = Obj::new()
        .put("id", epic_id.clone())
        .put("milestoneId", milestone_id)
        .put("code", epic_code.clone())
        .opt("title", plan.get("epicTitle").cloned())
        .opt("goal", plan.get("epicGoal").cloned())
        .put("ownerAgentId", master_id.clone())
        .put("order", epic_count + 1)
        .done();
    store.state.arr_mut("epics").push(new_epic.clone());

    let track_id = uid("track");
    let v1_count = store
        .state
        .arr("tracks")
        .iter()
        .filter(|t| t.at("version").as_f64() == Some(1.0))
        .count();
    let track_code = format!("T{}", v1_count + 1);
    let now = now_iso();
    let new_track = Obj::new()
        .put("id", track_id.clone())
        .put("epicId", epic_id)
        .put("code", track_code.clone())
        .opt("title", plan.get("trackTitle").cloned())
        .opt("description", plan.get("trackDescription").cloned())
        .put("version", 1)
        .put("lineageId", uid("lineage"))
        .put("status", "running")
        .put("modifiedBy", crate::trf!("{} (主控)", "{} (main)", tpl(&master, "name")))
        .put("createdAt", now.clone())
        .put("updatedAt", now.clone())
        .put(
            "logs",
            json!([{
                "id": uid("log"),
                "timestamp": now,
                "agentId": master_id,
                "type": "supervisor",
                "message": if crate::util::is_en() {
                    format!(
                        "{} ({}) broke down the request{}: epic {} and track v1, {} steps assigned.",
                        tpl(&master, "name"),
                        tpl(&master, "model"),
                        if used_llm { " with the LLM" } else { "" },
                        epic_code,
                        plan.arr("tasks").len()
                    )
                } else {
                    format!(
                        "{} ({}) {}需求拆解，生成大计划 {} 与执行条线 v1，共分配 {} 个小计划。",
                        tpl(&master, "name"),
                        tpl(&master, "model"),
                        if used_llm { "通过大模型" } else { "已完成" },
                        epic_code,
                        plan.arr("tasks").len()
                    )
                },
            }]),
        )
        .done();
    store.state.arr_mut("tracks").push(new_track.clone());

    let raw_tasks: Vec<Value> = if plan.arr("tasks").is_empty() {
        build_local_feature_plan(clean).arr("tasks").to_vec()
    } else {
        plan.arr("tasks").to_vec()
    };

    for (idx, t) in raw_tasks.iter().enumerate() {
        let tier = if TIERS.contains(&t.s("tier")) { t.s("tier") } else { "balanced" };
        let mut assignee = pick_agent_for_tier(&store.state, tier);
        if assignee.is_null() {
            assignee = Value::from("agent-master");
        }
        let title = match t.get("title") {
            Some(v) if truthy(v) => v.clone(),
            _ => Value::from(crate::trf!("子任务 {}", "Step {}", idx + 1)),
        };
        let detail = match t.get("detail") {
            Some(v) if truthy(v) => v.clone(),
            _ => Value::from(""),
        };
        let task = json!({
            "id": uid("task"),
            "trackId": track_id,
            "title": title,
            "detail": detail,
            "assignedAgentId": assignee,
            "status": if idx == 0 { "running" } else { "todo" },
            "progress": if idx == 0 { 15 } else { 0 },
            "order": idx + 1,
        });
        store.state.arr_mut("tasks").push(task);
    }

    store.push_master_message(json!({
        "role": "master",
        "kind": "brief",
        "relatedTrackId": track_id,
        "content": crate::trf!(
            "已拆解新需求「{}」（{} · {} v1），共 {} 步，已分派给对应 Sub-Agent 开始执行。",
            "Broke down \"{}\" ({} · {} v1) into {} steps and handed them to the sub-agents.",
            tpl(&new_epic, "title"),
            epic_code,
            track_code,
            raw_tasks.len()
        ),
    }));

    store.consume_model_quota(master.s("model"), 2.0, 18000.0);
    store.sync_agent_statuses();
    store.broadcast_state();
    Ok(json!({ "epic": new_epic, "track": new_track, "usedLLM": used_llm }))
}

fn build_master_status_report(state: &Value) -> String {
    let tracks = state.arr("tracks");
    let active: Vec<&Value> = tracks.iter().filter(|t| t.s("status") != "superseded").collect();
    let lines: Vec<String> = active
        .iter()
        .map(|tr| {
            let track_id = tr.s("id");
            let t_tasks: Vec<&Value> = sorted_task_idxs(state, |t| {
                id_eq(t, "trackId", track_id) && t.s("status") != "cancelled"
            })
            .into_iter()
            .map(|i| &state.arr("tasks")[i])
            .collect();
            let done = t_tasks.iter().filter(|t| t.s("status") == "done").count();
            let pct = if t_tasks.is_empty() {
                0.0
            } else {
                js_round(t_tasks.iter().map(|t| t.n("progress")).sum::<f64>() / t_tasks.len() as f64)
            };
            let current = ["blocked", "running", "todo"]
                .iter()
                .find_map(|st| t_tasks.iter().find(|t| t.s("status") == *st))
                .copied();
            let worker = current.and_then(|c| {
                state.arr("agents").iter().find(|a| a.get("id") == c.get("assignedAgentId"))
            });
            let step_info = crate::trf!(
                "第 {}/{} 步 · {}%",
                "step {}/{} · {}%",
                (done + usize::from(current.is_some())).min(t_tasks.len()),
                t_tasks.len(),
                num_str(pct)
            );
            let (code, title) = (tpl(tr, "code"), tpl(tr, "title"));
            match tr.s("status") {
                "needs_input" => crate::trf!(
                    "• {code}「{title}」（{step_info}）：【需你拍板】{}",
                    "• {code} \"{title}\" ({step_info}): [needs your call] {}",
                    or_str(tr.at("pendingPrompt"), "title", "")
                ),
                "review_ready" => crate::trf!("• {code}「{title}」（100%）：【待验收】全部步骤已完成", "• {code} \"{title}\" (100%): [ready for review] all steps done"),
                "done" => crate::trf!("• {code}「{title}」：已完成", "• {code} \"{title}\": done"),
                _ => crate::trf!(
                    "• {code}「{title}」（{step_info}）：{} 正在做「{}」",
                    "• {code} \"{title}\" ({step_info}): {} is on \"{}\"",
                    worker.map(|w| or_str(w, "name", "Sub-Agent")).unwrap_or_else(|| "Sub-Agent".into()),
                    current.map(|c| or_str(c, "title", "")).unwrap_or_default()
                ),
            }
        })
        .collect();

    let superseded = tracks.len() - active.len();
    crate::trf!(
        "当前共 {} 条生效计划（另有 {} 条已作废归档）：\n{}",
        "{} active plans ({} superseded and archived):\n{}",
        active.len(),
        superseded,
        lines.join("\n")
    )
}

/// Returns `(plainRestatement, questions)`.
fn build_alignment_draft(raw_prompt: &str) -> Result<(String, Vec<String>), String> {
    let raw = raw_prompt.trim();
    let lead = re(
        "^(我想|帮我|请帮我|麻烦|请|需要|我要|准备|打算|想要|开发一个|新增一个|增加一个|做一个|加上一个|开发|新增|增加|做个|加上)+",
    )?;
    let tail = re("(的新功能|的功能|功能|需求|任务)+$")?;
    let without_lead = lead.replace(raw, "").to_string();
    let cleaned = tail.replace(&without_lead, "").trim().to_string();
    let goal = if cleaned.is_empty() { raw.to_string() } else { cleaned };
    let restatement = crate::trf!(
        "你的目标是让系统支持「{goal}」，用起来顺手直观，并且不影响现有功能的正常使用。",
        "You want the system to support \"{goal}\", easy to use and without breaking anything that works today."
    );
    let questions = vec![
        crate::trf!(
            "触发方式与使用场景：你希望在什么入口或时机触发「{goal}」？（推荐：先提供明确的操作入口，同时支持按需自动触发）",
            "Trigger and use: where or when should \"{goal}\" kick in? (Recommended: a clear entry point first, plus automatic triggering when needed)"
        ),
        crate::util::tr(
            "异常与边界处理：遇到空数据、重复操作或执行失败时，希望如何提示和兜底？（推荐：保留原状不破坏数据，并给出清晰可读的提示）",
            "Errors and edge cases: what should happen with empty data, repeats or failures? (Recommended: leave data untouched and show a clear message)",
        )
        .to_string(),
        crate::util::tr(
            "验收标准与兼容范围：做到什么效果算达标？是否需要完全兼容现有历史数据与流程？（推荐：核心路径跑通且完全兼容现有流程）",
            "Done criteria and compatibility: what counts as done? Must it stay fully compatible with existing data and flows? (Recommended: the core path works and nothing existing breaks)",
        )
        .to_string(),
    ];
    Ok((restatement, questions))
}

fn resolve_pending_alignment_messages(state: &mut Value) {
    for m in state.arr_mut("masterMessages") {
        if m.s("role") == "master"
            && m.s("kind") == "decision"
            && !m.t("relatedTrackId")
            && m.at("resolved") == &Value::Bool(false)
        {
            m.set("resolved", true);
        }
    }
}

fn enriched_prompt(pending: &Value) -> String {
    let raw = tpl(pending, "rawPrompt");
    let lines: Vec<String> = pending
        .arr("answers")
        .iter()
        .enumerate()
        .map(|(i, item)| format!("{}. {} => {}", i + 1, tpl(item, "q"), tpl(item, "a")))
        .collect();
    if lines.is_empty() {
        raw
    } else {
        crate::trf!("{raw}\n已确认需求细节：\n{}", "{raw}\nConfirmed details:\n{}", lines.join("\n"))
    }
}

/// Finishes the alignment gate: creates the plan (lock released while it runs) and answers
/// `{ messages, alignmentConfirmed: true, epic, track, usedLLM }`.
fn confirm_alignment(shared: &Shared, prompt: &str) -> R {
    let created = create_feature_plan(shared, prompt)?;
    let guard = lock(shared);
    let mut out = json!({
        "messages": last_two_messages(&guard.state),
        "alignmentConfirmed": true,
    });
    merge_into(&mut out, &created);
    Ok(out)
}

/// Body: `{ message, trackId, selectedOption, action }`.
/// Async in JS (may call an LLM endpoint or `claude --resume`): lock only around state access.
/// Body: `{ agentId, trackId, message, answers }`. Answers the question a session is waiting on
/// the way that app's own card does: Antigravity takes the picks directly; Claude and Codex take
/// the answer as your next message.
pub fn answer_question(shared: &Shared, body: &Value) -> R {
    let pending = {
        let guard = lock(shared);
        guard
            .state
            .arr("agents")
            .iter()
            .find(|a| a.at("id") == body.at("agentId"))
            .map(|a| a.at("pendingQuestion").clone())
            .unwrap_or(Value::Null)
    };
    if pending.s("provider") == "antigravity" {
        crate::session_sync::answer_antigravity_question(&pending, body.at("answers"), &json!({}))
            .map_err(|e| crate::trf!("没能把回答交给 Antigravity：{e}", "Couldn't pass the answer to Antigravity: {e}"))?;
        let mut guard = lock(shared);
        if let Some(agent) = guard.state.arr_mut("agents").iter_mut().find(|a| a.at("id") == body.at("agentId")) {
            if let Some(o) = agent.as_object_mut() {
                o.remove("pendingQuestion");
            }
        }
        guard.push_master_message(
            Obj::new()
                .put("role", "user")
                .put("content", body.s("message"))
                .opt("relatedTrackId", body.opt_s("trackId").map(str::to_string))
                .done(),
        );
        guard.broadcast_state();
        return Ok(json!({ "messages": last_two_messages(&guard.state), "mode": "answered" }));
    }
    chat_with_master(shared, &json!({ "message": body.at("message").clone(), "trackId": body.at("trackId").clone() }))
}

/// Hands a message to a Claude session and records what came of it. `Ok(Err(()))`: it could not be
/// delivered this way.
fn forward_to_claude(
    shared: &Shared,
    harness_session: &Value,
    clean_text: &str,
    chat_track_id: &Option<String>,
) -> Result<Result<Value, ()>, String> {
    let session_id = harness_session.at("sessionId").clone();
    let started = now_iso();
    let fwd = crate::session_sync::forward_chat_to_claude_session(
        harness_session,
        clean_text,
        &json!({}),
    );
    if fwd.s("mode") == "refused_bypass" {
        let mut guard = lock(shared);
        guard.push_master_message(
            Obj::new()
                .put("role", "master")
                .put("kind", "brief")
                .put("sessionId", session_id.clone())
                .opt("relatedTrackId", chat_track_id.clone())
                .put(
                    "content",
                    crate::util::tr(
                        "这条消息没有送进去：这个 Claude 会话开着「跳过所有权限确认」，Claude 为了安全不接收看板等外部程序发来的消息。请点上方「回到 Claude」在原窗口里发；想以后从看板发，可以在 Claude 里把这个会话的权限模式改成「自动」或普通模式。",
                        "Not delivered: this Claude session skips all permission prompts, so for safety Claude won't take messages from outside apps like the board. Use \"Back to Claude\" above to send it there. To send from the board later, switch the session's permission mode to Auto or default in Claude.",
                    ),
                )
                .done(),
        );
        guard.broadcast_state();
        return Ok(Ok(json!({ "messages": last_two_messages(&guard.state), "mode": "refused" })));
    }
    if fwd.s("mode") == "window_open" {
        let mut guard = lock(shared);
        guard.push_master_message(
            Obj::new()
                .put("role", "master")
                .put("kind", "brief")
                .put("sessionId", session_id.clone())
                .opt("relatedTrackId", chat_track_id.clone())
                .put(
                    "content",
                    crate::util::tr(
                        "没能把消息送进这个 Claude 会话的窗口。请点上方「回到 Claude」在原窗口里发。",
                        "Couldn't deliver the message to this Claude session's window. Use \"Back to Claude\" above to send it there.",
                    ),
                )
                .done(),
        );
        guard.broadcast_state();
        return Ok(Ok(json!({ "messages": last_two_messages(&guard.state), "mode": "refused" })));
    }
    if fwd.s("mode") == "delivered" {
        // In the session's own window now; its answer comes back with the session sync.
        // If the session does not start on it, say so instead of leaving you waiting.
        let watch = shared.clone();
        let sid = session_id.as_str().unwrap_or("").to_string();
        let track = chat_track_id.clone();
        let sent_ms = crate::util::now_ms();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(20));
            if crate::session_sync::claude_picked_up_since(&sid, sent_ms as f64) {
                return;
            }
            let mut guard = lock(&watch);
            guard.push_master_message(
                Obj::new()
                    .put("role", "master")
                    .put("kind", "brief")
                    .put("sessionId", sid.clone())
                    .opt("relatedTrackId", track)
                    .put(
                        "content",
                        crate::util::tr(
                            "消息已经送进这个 Claude 会话，但它 20 秒内没有开始处理。Claude 有时会先把这类消息留着，等你回到它的窗口再处理：请点上方「回到 Claude」在原窗口里看一下，必要时在那里再发一次。",
                            "The message reached this Claude session, but it didn't start within 20 seconds. Claude sometimes holds such messages until you return to its window: use \"Back to Claude\" above to check, and resend there if needed.",
                        ),
                    )
                    .done(),
            );
            guard.broadcast_state();
        });
        let mut guard = lock(shared);
        guard.broadcast_state();
        return Ok(Ok(json!({ "messages": last_two_messages(&guard.state), "mode": "delivered" })));
    }
    if fwd.s("mode") == "resumed" && fwd.t("reply") {
        let mut guard = lock(shared);
        // The reply is already in the session's own log: read it from there, so the chat
        // shows it once and not a second time from the CLI's output.
        crate::session_sync::sync_harness_session_into_store(&mut guard, &Value::Null);
        let mirrored = guard.state.arr("masterMessages").iter().any(|m| {
            m.s("role") == "master"
                && m.s("source") == "harness-sync"
                && m.get("sessionId") == Some(&session_id)
                && m.s("timestamp") > started.as_str()
        });
        if mirrored {
            guard.broadcast_state();
            return Ok(Ok(json!({ "messages": last_two_messages(&guard.state), "mode": "resumed" })));
        }
        guard.push_master_message(
            Obj::new()
                .put("role", "master")
                .put("kind", "reply")
                .put("source", "harness-sync")
                .put("sessionId", session_id)
                .opt("relatedTrackId", chat_track_id.clone())
                .put("content", fwd.at("reply").clone())
                .done(),
        );
        guard.broadcast_state();
        return Ok(Ok(json!({ "messages": last_two_messages(&guard.state), "mode": "resumed" })));
    }
    if fwd.s("mode") == "busy" {
        let bus_payload = Obj::new()
            .put("from", "human")
            .put("to", "claude")
            .put("content", clean_text.to_string())
            .put("kind", "chat")
            .opt("trackId", chat_track_id.clone())
            .put("pushToast", false)
            .done();
        crate::bus::send_bus_message(shared, &bus_payload)?;
        let mut guard = lock(shared);
        guard.push_master_message(
            Obj::new()
                .put("role", "master")
                .put("kind", "brief")
                .put("source", "harness-sync")
                .put("sessionId", session_id)
                .opt("relatedTrackId", chat_track_id.clone())
                .opt("content", fwd.get("reason").cloned())
                .done(),
        );
        guard.broadcast_state();
        return Ok(Ok(json!({ "messages": last_two_messages(&guard.state), "mode": "busy" })));
    }
    Ok(Err(()))
}

pub fn chat_with_master(shared: &Shared, body: &Value) -> R {
    let mut guard = lock(shared);

    let master = find_master(&guard.state);
    let message = body.opt_s("message");
    let selected = body.opt_s("selectedOption");
    let track_id = body.opt_s("trackId");
    let action = body.opt_s("action");
    let clean_text = message.or(selected).unwrap_or("").trim().to_string();

    if clean_text.is_empty() && track_id.is_none() {
        return Err(crate::util::tr("请输入与主控交流的内容", "Type a message for the main agent").to_string());
    }

    let user_display = match (selected, message) {
        (Some(s), Some(m)) => format!("{s}（{m}）"),
        (Some(s), None) => s.to_string(),
        _ => clean_text.clone(),
    };
    guard.push_master_message(
        Obj::new()
            .put("role", "user")
            .put("content", user_display)
            .opt("relatedTrackId", track_id)
            .done(),
    );

    // Case 1: explicit action / decision reply on a track.
    if let Some(tid) = track_id {
        if action.is_some() || selected.is_some() {
            let act = action.unwrap_or("reply");
            let request = Obj::new()
                .put("action", act)
                .opt("selectedOption", selected)
                .opt("message", message)
                .done();
            let updated = respond_to_track(&mut guard, tid, &request)?;
            let (code, title) = (tpl(&updated, "code"), tpl(&updated, "title"));
            let reply = match act {
                "approve" => crate::trf!("收到，{code}「{title}」已验收通过并归档。", "Got it. {code} \"{title}\" is approved and archived."),
                "reject" => {
                    crate::trf!("明白，我已将 {code}「{title}」打回并通知执行体按你的意见补充修改。", "Understood. I sent {code} \"{title}\" back and asked the workers to make your changes.")
                }
                _ => crate::trf!(
                    "收到，我已安排团队按「{}」继续推进 {code}，有进展再向你汇报。",
                    "Got it. The team will continue {code} with \"{}\"; I'll report back on progress.",
                    match selected {
                        Some(s) => s.to_string(),
                        None => tpl(body, "message"),
                    }
                ),
            };
            guard.push_master_message(json!({
                "role": "master",
                "kind": "reply",
                "relatedTrackId": tid,
                "content": reply,
            }));
            guard.broadcast_state();
            return Ok(json!({ "messages": last_two_messages(&guard.state) }));
        }
    }

    // Case 1b: active requirements-alignment clarification gate.
    if guard.state.at("pendingAlignment").s("status") == "clarifying" {
        let mut pending = guard.state.at("pendingAlignment").clone();
        resolve_pending_alignment_messages(&mut guard.state);

        if re(r"(取消|算了|重来|不用做了|(?i)\bcancel\b|never ?mind)")?.is_match(&clean_text) {
            guard.state.set("pendingAlignment", Value::Null);
            guard.push_master_message(json!({
                "role": "master",
                "kind": "reply",
                "content": crate::util::tr("好的，已取消本次需求对齐与建单。有新想法随时告诉我。", "OK, canceled this request. Tell me whenever you have a new idea."),
            }));
            guard.broadcast_state();
            return Ok(json!({
                "messages": last_two_messages(&guard.state),
                "alignmentCancelled": true,
            }));
        }

        if re("(跳过追问|直接开始|全部明确|都明确了|确认开始|开始做|(?i)start now)")?.is_match(&clean_text) {
            let prompt = enriched_prompt(&pending);
            guard.state.set("pendingAlignment", Value::Null);
            guard.push_master_message(json!({
                "role": "master",
                "kind": "brief",
                "content": crate::util::tr("需求已全部明确，现在按确认后的效果开始制定计划并执行。", "Everything's clear. Planning and starting now."),
            }));
            drop(guard);
            return confirm_alignment(shared, &prompt);
        }

        let idx = pending.n("currentQuestionIdx").max(0.0) as usize;
        let total = pending.arr("questions").len();
        let current_q = pending
            .arr("questions")
            .get(idx)
            .filter(|q| truthy(q))
            .cloned()
            .unwrap_or_else(|| Value::from(crate::util::tr("补充细节", "More details")));
        pending.arr_mut("answers").push(json!({ "q": current_q, "a": clean_text }));
        let next_idx = idx + 1;
        pending.set("currentQuestionIdx", next_idx);

        if next_idx < total {
            let next_q = js_str(pending.arr("questions").get(next_idx));
            guard.state.set("pendingAlignment", pending.clone());
            guard.push_master_message(json!({
                "role": "master",
                "kind": "decision",
                "resolved": false,
                "options": [crate::util::tr("按推荐方案", "Use the recommendation"), crate::util::tr("全部明确，直接开始", "All clear, start now")],
                "content": crate::trf!(
                    "收到（已确认 {next_idx}/{total}）。\n接下来确认第 {}/{total} 个不明确点：\n{next_q}",
                    "Got it ({next_idx}/{total} confirmed).\nNext, question {}/{total}:\n{next_q}",
                    next_idx + 1
                ),
            }));
            guard.broadcast_state();
            return Ok(json!({
                "messages": last_two_messages(&guard.state),
                "pendingAlignment": pending,
            }));
        }

        let prompt = enriched_prompt(&pending);
        guard.state.set("pendingAlignment", Value::Null);
        guard.push_master_message(json!({
            "role": "master",
            "kind": "brief",
            "content": crate::trf!(
                "需求细节已全部明确（共 {total} 项），现在按确认后的效果开始制定计划并执行。",
                "All {total} details are clear. Planning and starting now."
            ),
        }));
        drop(guard);
        return confirm_alignment(shared, &prompt);
    }

    let lower = clean_text.to_lowercase();

    // Case 2a: quick approve / reply to the latest pending track.
    // A message written in a session's chat belongs to that session: the board never reads it
    // as a shortcut for some other task. Shortcuts apply only to the board's own tasks (no
    // session behind them), and only to the task the message was written in, if any.
    let target_has_session = track_id
        .and_then(|tid| guard.state.arr("tracks").iter().find(|t| t.s("id") == tid))
        .is_some_and(|t| t.t("sessionId") || t.at("harnessSession").t("sessionId"));
    let first_with_status = |state: &Value, status: &str| -> Option<Value> {
        if target_has_session {
            return None;
        }
        state
            .arr("tracks")
            .iter()
            .filter(|t| !t.t("sessionId") && !t.at("harnessSession").t("sessionId"))
            .find(|t| t.s("status") == status && track_id.map_or(true, |tid| t.s("id") == tid))
            .cloned()
    };
    let pending_review = first_with_status(&guard.state, "review_ready");
    let pending_decision = first_with_status(&guard.state, "needs_input");

    if let Some(review) = pending_review.filter(|_| clean_text.contains("通过") || clean_text.contains("验收") || clean_text.contains("同意") || {
        let low = clean_text.to_lowercase();
        low.contains("approve") || low.contains("lgtm")
    }) {
        let rid = review.s("id").to_string();
        respond_to_track(&mut guard, &rid, &json!({ "action": "approve", "message": clean_text }))?;
        guard.push_master_message(json!({
            "role": "master",
            "kind": "reply",
            "relatedTrackId": rid,
            "content": crate::trf!(
                "收到，{}「{}」已验收通过。",
                "Got it. {} \"{}\" is approved.",
                tpl(&review, "code"),
                tpl(&review, "title")
            ),
        }));
        guard.broadcast_state();
        return Ok(json!({ "messages": last_two_messages(&guard.state) }));
    }

    if let Some(decision) =
        pending_decision.filter(|_| re(r"(方案\s*[ab]|黑名单|版本号)").map(|r| r.is_match(&lower)).unwrap_or(false))
    {
        let did = decision.s("id").to_string();
        let wants_b = lower.contains('b') || lower.contains("版本号");
        let matched = decision
            .at("pendingPrompt")
            .arr("options")
            .iter()
            .filter_map(Value::as_str)
            .find(|o| !wants_b || o.contains('B') || o.contains("版本号"))
            .filter(|o| !o.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| clean_text.clone());
        respond_to_track(
            &mut guard,
            &did,
            &json!({ "action": "reply", "selectedOption": matched, "message": clean_text }),
        )?;
        guard.push_master_message(json!({
            "role": "master",
            "kind": "reply",
            "relatedTrackId": did,
            "content": crate::trf!(
                "收到，我已按「{matched}」安排恢复执行 {}。",
                "Got it. Resuming {} with \"{matched}\".",
                tpl(&decision, "code")
            ),
        }));
        guard.broadcast_state();
        return Ok(json!({ "messages": last_two_messages(&guard.state) }));
    }

    // Case 2b: fork / change plan.
    if re("(改计划|修改计划|换方案|分叉|作废)")?.is_match(&clean_text) {
        let target = first_with_status(&guard.state, "running").or_else(|| {
            guard.state.arr("tracks").iter().find(|t| t.s("status") != "superseded").cloned()
        });
        if let Some(target) = target {
            let base_title = re("(方案 v[0-9]+：|Plan v[0-9]+: )")?.replace(target.s("title"), "").to_string();
            let request = Obj::new()
                .put("title", crate::trf!("{base_title}（优化版）", "{base_title} (revised)"))
                .opt("description", target.get("description").cloned())
                .put("changeReason", clean_text.clone())
                .put("modifiedBy", crate::trf!("{} (主控 · 响应你的指令)", "{} (main · per your request)", tpl(&master, "name")))
                .done();
            let forked = fork_track(&mut guard, target.s("id"), &request)?;
            guard.broadcast_state();
            return Ok(json!({
                "messages": last_two_messages(&guard.state),
                "track": forked,
            }));
        }
    }

    // Case 2c-pre: forward to the SPECIFIC harness session bound to this track (never cross-talk).
    let chat_track: Option<Value> = track_id
        .and_then(|tid| guard.state.arr("tracks").iter().find(|t| id_eq(t, "id", tid)).cloned());
    let harness_session: Value = {
        let state = &guard.state;
        let sessions = state.arr("harnessSessions");
        match &chat_track {
            Some(tr) => Some(tr.at("harnessSession"))
                .filter(|s| truthy(s))
                .or_else(|| {
                    tr.opt_s("sessionId")
                        .and_then(|sid| sessions.iter().find(|s| id_eq(s, "sessionId", sid)))
                })
                .or_else(|| {
                    tr.opt_s("cwd").and_then(|cwd| sessions.iter().find(|s| id_eq(s, "cwd", cwd)))
                })
                .cloned()
                .unwrap_or(Value::Null),
            None => state.at("harnessSession").clone(),
        }
    };
    let mut harness_session = harness_session;
    if let Some(member) = crate::team::member_settings(&guard.state, harness_session.s("sessionId")) {
        harness_session.set("member", member);
    }
    let chat_track_id: Option<String> = chat_track.as_ref().map(|t| t.s("id").to_string());

    if harness_session.s("provider") == "claude"
        && harness_session.t("sessionId")
        && !guard.state.at("llmConfig").t("enabled")
    {
        drop(guard);
        let sid = harness_session.s("sessionId");
        // Nobody has this conversation open: its turn runs in the background and may take many
        // minutes. The session sync shows each step meanwhile.
        if crate::session_sync::claude_runs_in_background(&harness_session) {
            let (bg_shared, bg_session, bg_text, bg_track) = (shared.clone(), harness_session.clone(), clean_text.clone(), chat_track_id.clone());
            std::thread::spawn(move || {
                if matches!(forward_to_claude(&bg_shared, &bg_session, &bg_text, &bg_track), Ok(Ok(_))) {
                    return;
                }
                let mut guard = lock(&bg_shared);
                guard.push_master_message(
                    Obj::new()
                        .put("role", "master")
                        .put("kind", "brief")
                        .put("sessionId", bg_session.at("sessionId").clone())
                        .opt("relatedTrackId", bg_track)
                        .put("content", crate::util::tr("没能把消息送进这个 Claude 会话。请点上方「回到 Claude」在原窗口里发。", "Couldn't deliver the message to this Claude session. Use \"Back to Claude\" above to send it there."))
                        .done(),
                );
                guard.broadcast_state();
            });
            let mut guard = lock(shared);
            guard.broadcast_state();
            return Ok(json!({ "messages": last_two_messages(&guard.state), "mode": "started", "sessionId": sid }));
        }
        if let Ok(done) = forward_to_claude(shared, &harness_session, &clean_text, &chat_track_id)? {
            return Ok(done);
        }
        guard = lock(shared);
    }

    // Codex / Antigravity conversations: hand the message to that conversation's own CLI. A turn
    // there can run for many minutes, so it runs in the background; the session sync mirrors the
    // answer back into this chat.
    if matches!(harness_session.s("provider"), "codex" | "antigravity")
        && !guard.state.at("llmConfig").t("enabled")
    {
        let label = if harness_session.s("provider") == "codex" { "Codex" } else { "Antigravity" };
        let session_id = harness_session.at("sessionId").clone();
        let note = |guard: &mut std::sync::MutexGuard<'_, Store>, text: String| {
            guard.push_master_message(
                Obj::new()
                    .put("role", "master")
                    .put("kind", "brief")
                    .put("sessionId", session_id.clone())
                    .opt("relatedTrackId", chat_track_id.clone())
                    .put("content", text)
                    .done(),
            );
            guard.broadcast_state();
        };
        drop(guard);
        match crate::session_sync::cli_session_forward_target(&harness_session, &json!({})) {
            Some(Err(_)) => {
                // In the middle of a task: hand it to that app the way its own box would, and
                // say what it will do with it (Codex: its queue; Antigravity: its own default).
                let text = match crate::session_sync::deliver_mid_task(&harness_session, &clean_text, &json!({})) {
                    Ok(note) => note,
                    Err(error) => crate::trf!("没能把消息送进 {label} 会话：{error}", "Couldn't deliver the message to the {label} session: {error}"),
                };
                let mut guard = lock(shared);
                note(&mut guard, text);
                return Ok(json!({ "messages": last_two_messages(&guard.state), "mode": "busy" }));
            }
            Some(Ok(bin)) => {
                let (bg_shared, bg_session, bg_text) = (shared.clone(), harness_session.clone(), clean_text.clone());
                let (bg_sid, bg_track) = (session_id.clone(), chat_track_id.clone());
                std::thread::spawn(move || {
                    let started = now_iso();
                    let fwd = crate::session_sync::forward_chat_to_cli_session(&bg_session, &bin, &bg_text, &json!({}));
                    let mut guard = lock(&bg_shared);
                    let mirrored = guard.state.arr("masterMessages").iter().any(|m| {
                        m.s("role") == "master"
                            && m.s("source") == "harness-sync"
                            && m.get("sessionId") == Some(&bg_sid)
                            && m.s("timestamp") > started.as_str()
                    });
                    let content = if matches!(fwd.s("mode"), "queued" | "delivered") {
                        return;
                    } else if fwd.s("mode") == "resumed" {
                        if mirrored || !fwd.t("reply") {
                            return;
                        }
                        fwd.s("reply").to_string()
                    } else {
                        crate::trf!("没能把消息送进 {label} 会话：{}", "Couldn't deliver the message to the {label} session: {}", fwd.s("error"))
                    };
                    guard.push_master_message(
                        Obj::new()
                            .put("role", "master")
                            .put("kind", "reply")
                            .put("sessionId", bg_sid)
                            .opt("relatedTrackId", bg_track)
                            .put("content", content)
                            .done(),
                    );
                    guard.broadcast_state();
                });
                let mut guard = lock(shared);
                guard.broadcast_state();
                return Ok(json!({ "messages": last_two_messages(&guard.state), "mode": "forwarded" }));
            }
            None => {
                let mut guard = lock(shared);
                note(&mut guard, crate::trf!("这台电脑上没找到 {label} 的命令行，消息没能送进它的会话。", "No {label} command line on this Mac, so the message couldn't reach its session."));
                return Ok(json!({ "messages": last_two_messages(&guard.state), "mode": "unavailable" }));
            }
        }
    }

    // Case 2c: new feature / task -> plain-language restatement, then clarify one by one.
    if re("(新增|增加|开发|做个|加上|功能|需求|新任务)")?.is_match(&clean_text) {
        let (restatement, questions) = build_alignment_draft(&clean_text)?;
        let pending = json!({
            "id": uid("align"),
            "rawPrompt": clean_text,
            "plainRestatement": restatement,
            "questions": questions,
            "answers": [],
            "currentQuestionIdx": 0,
            "status": "clarifying",
            "createdAt": now_iso(),
        });
        guard.state.set("pendingAlignment", pending.clone());
        let (n, first) = (questions.len(), &questions[0]);
        guard.push_master_message(json!({
            "role": "master",
            "kind": "decision",
            "resolved": false,
            "options": [crate::util::tr("按推荐方案", "Use the recommendation"), crate::util::tr("跳过追问，直接开始", "Skip questions, start now")],
            "content": crate::trf!(
                "我先用通俗的话复述一下你想达到的效果：\n{restatement}\n\n在动手前有 {n} 个细节想挨个和你确认，全部明确后再开始做。\n先确认第 1/{n} 个问题：\n{first}",
                "Here's what I understand you want:\n{restatement}\n\nBefore starting I'd like to confirm {n} details, one at a time.\nQuestion 1/{n}:\n{first}"
            ),
        }));
        guard.broadcast_state();
        return Ok(json!({
            "messages": last_two_messages(&guard.state),
            "pendingAlignment": pending,
        }));
    }

    // Case 2e: executive progress report (default fallback).
    let report = build_master_status_report(&guard.state);
    guard.consume_model_quota(master.s("model"), 1.0, 18000.0);
    guard.push_master_message(json!({ "role": "master", "kind": "brief", "content": report }));
    guard.broadcast_state();
    Ok(json!({ "messages": last_two_messages(&guard.state) }))
}
