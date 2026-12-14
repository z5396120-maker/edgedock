use super::*;
use crate::store::{create_seed_state, Store};
use crate::util::V;
use serde_json::{json, Value};

fn store() -> Store {
    Store::in_memory(create_seed_state())
}

fn track<'a>(store: &'a Store, id: &str) -> &'a Value {
    store.state.arr("tracks").iter().find(|t| t.s("id") == id).expect("track exists")
}

fn task<'a>(store: &'a Store, id: &str) -> &'a Value {
    store.state.arr("tasks").iter().find(|t| t.s("id") == id).expect("task exists")
}

fn masters(store: &Store) -> Vec<&Value> {
    store.state.arr("agents").iter().filter(|a| a.s("role") == "master").collect()
}

fn basic_plan(store: &mut Store) -> Value {
    quick_start_plan(
        store,
        &json!({
            "planTitle": "  Ship the Rust backend ",
            "sourceClient": "Claude Code",
            "master": { "name": "Claude Code", "model": "claude-fable-5-2" },
            "steps": [
                { "title": "Port the store" },
                { "title": "Port the orchestrator", "detail": " state machine " },
                { "title": "Review", "dept": "review", "agent": "Reviewer" },
            ],
        }),
    )
    .expect("quick start succeeds")
}

#[test]
fn quick_start_builds_a_clean_workspace() {
    let mut store = store();
    let out = basic_plan(&mut store);

    assert_eq!(out.s("projectName"), "Ship the Rust backend");
    assert_eq!(out.s("boardUrl"), "http://127.0.0.1:3456/");
    assert_eq!(out.at("track").s("status"), "running");
    assert_eq!(out.at("track").s("code"), "T1");
    assert_eq!(out.at("track").s("description"), "来源：Claude Code");
    assert_eq!(out.at("track").s("ownerAgentId"), "agent-master-claude-code");
    let tasks = out.arr("tasks");
    assert_eq!(tasks.len(), 3);
    assert_eq!(tasks[0].s("status"), "running");
    assert_eq!(tasks[0].at("progress"), &json!(10));
    assert!(tasks[0].get("startedAt").is_some());
    assert_eq!(tasks[1].s("status"), "pending");
    assert_eq!(tasks[1].s("detail"), "state machine");
    assert!(tasks[1].get("startedAt").is_none());
    assert_eq!(tasks[0].s("assignedAgentId"), "agent-master-claude-code");

    let state = &store.state;
    assert!(state.get("simulationRunning").is_none());
    assert_eq!(state.arr("milestones").len(), 1);
    assert_eq!(state.arr("epics")[0].s("code"), "E1.1");
    let m = masters(&store);
    assert_eq!(m.len(), 1);
    assert_eq!(m[0].s("name"), "Claude Code");
    assert_eq!(m[0].s("model"), "claude-fable-5-2");
    assert_eq!(m[0].s("status"), "working");

    let reviewer = state.arr("agents").iter().find(|a| a.s("name") == "Reviewer").unwrap();
    assert_eq!(reviewer.s("role"), "sub");
    assert_eq!(reviewer.s("tier"), "fast");
    assert_eq!(reviewer.s("ownerMasterId"), "agent-master-claude-code");
    assert_eq!(tasks[2].s("assignedAgentId"), reviewer.s("id"));
    assert_eq!(state.arr("departments")[0].s("name"), "复审验收");
    assert_eq!(state.arr("departments")[0].s("leadAgentId"), reviewer.s("id"));
    assert_eq!(state.arr("commChannels").len(), 1);

    let last = state.arr("masterMessages").last().unwrap();
    assert_eq!(
        last.s("content"),
        "[Claude Code] 已同步工程计划「Ship the Rust backend」（3 个步骤），当前主线 T1 v1 正在实时跟踪进度。"
    );
}

#[test]
fn quick_start_rejects_bad_payloads_without_touching_state() {
    let mut store = store();
    assert_eq!(quick_start_plan(&mut store, &json!([])).unwrap_err(), "quickStartPlan 载荷必须为 JSON 对象");
    assert_eq!(quick_start_plan(&mut store, &json!({})).unwrap_err(), "planTitle 不能为空");
    assert_eq!(
        quick_start_plan(&mut store, &json!({ "planTitle": "x", "steps": [] })).unwrap_err(),
        "steps 必须为非空数组"
    );
    let before = store.state.clone();
    assert_eq!(
        quick_start_plan(
            &mut store,
            &json!({ "planTitle": "x", "steps": [{ "title": "ok" }, { "title": "  " }, 7] })
        )
        .unwrap_err(),
        "steps[1].title 不能为空"
    );
    assert_eq!(store.state, before);
}

#[test]
fn report_progress_drives_track_status() {
    let mut store = store();
    let plan = quick_start_plan(
        &mut store,
        &json!({
            "planTitle": "Progress",
            "steps": [{ "title": "one" }, { "title": "two" }],
        }),
    )
    .unwrap();
    let track_id = plan.at("track").s("id").to_string();
    let (t1, t2) = (
        plan.arr("tasks")[0].s("id").to_string(),
        plan.arr("tasks")[1].s("id").to_string(),
    );

    assert_eq!(
        report_task_progress(&mut store, "task-nope", &json!({})).unwrap_err(),
        "未找到任务: task-nope"
    );
    assert_eq!(
        report_task_progress(&mut store, &t1, &json!({ "status": "todo" })).unwrap_err(),
        "无效的任务状态: todo"
    );
    assert_eq!(
        report_task_progress(&mut store, &t1, &json!({ "progress": "50" })).unwrap_err(),
        "progress 必须为数字"
    );
    assert_eq!(
        report_task_progress(&mut store, &t1, &json!({ "tokensUsed": -1 })).unwrap_err(),
        "tokensUsed 必须为非负数字"
    );

    // Plain progress keeps the track running and stores whole numbers as integers.
    let out = report_task_progress(&mut store, &t1, &json!({ "progress": 49.5 })).unwrap();
    assert_eq!(out.at("task").at("progress"), &json!(50));
    assert_eq!(out.at("track").s("status"), "running");

    // Blocked -> needs_input with one notification.
    let out = report_task_progress(
        &mut store,
        &t1,
        &json!({ "status": "blocked", "outputSummary": "Need a decision", "watch": { "pid": 4242, "total": 9.6, "logPath": " /tmp/x.log " } }),
    )
    .unwrap();
    assert_eq!(out.at("track").s("status"), "needs_input");
    assert_eq!(out.at("task").at("watch"), &json!({ "pid": 4242, "logPath": "/tmp/x.log", "total": 10 }));
    assert_eq!(out.at("task").s("watchState"), "watching");
    let notif = &store.state.arr("notifications")[0];
    assert_eq!(notif.s("kind"), "needs_input");
    assert_eq!(notif.s("title"), "T1 需要人工介入");
    assert_eq!(notif.s("message"), "Need a decision");
    assert_eq!(masters(&store)[0].s("status"), "waiting_human");

    // A human reply unblocks it.
    let replied = respond_to_track(
        &mut store,
        &track_id,
        &json!({ "action": "reply", "selectedOption": "方案 A", "message": "go" }),
    )
    .unwrap();
    assert_eq!(replied.s("status"), "running");
    assert_eq!(task(&store, &t1).s("status"), "running");
    assert!(store.state.arr("notifications")[0].t("resolved"));
    assert!(replied.arr("logs").last().unwrap().s("message").contains("「方案 A — go」"));

    // progress 100 without a status implies done; all done -> review_ready + prompt + toast.
    let out = report_task_progress(&mut store, &t1, &json!({ "progress": 100 })).unwrap();
    assert_eq!(out.at("task").s("status"), "done");
    assert_eq!(out.at("task").s("watchState"), "finished");
    assert_eq!(out.at("track").s("status"), "running");
    let out = report_task_progress(&mut store, &t2, &json!({ "status": "done", "tokensUsed": 5000 })).unwrap();
    assert_eq!(out.at("task").at("progress"), &json!(100));
    assert_eq!(out.at("track").s("status"), "review_ready");
    let prompt = out.at("track").at("pendingPrompt");
    assert_eq!(prompt.s("kind"), "review");
    assert_eq!(prompt.s("title"), "验收确认：Progress");
    assert_eq!(prompt.at("options"), &json!(["确认验收通过", "退回继续修改"]));
    assert_eq!(store.state.arr("notifications")[0].s("kind"), "review_ready");
    assert_eq!(masters(&store)[0].s("status"), "reviewing");

    // Reject reopens the last task, approve archives the track.
    let rejected = respond_to_track(&mut store, &track_id, &json!({ "action": "reject" })).unwrap();
    assert_eq!(rejected.s("status"), "running");
    assert!(rejected.get("pendingPrompt").is_none());
    assert_eq!(task(&store, &t2).at("progress"), &json!(70));
    let approved =
        respond_to_track(&mut store, &track_id, &json!({ "action": "approve", "message": "LGTM" })).unwrap();
    assert_eq!(approved.s("status"), "done");
    assert_eq!(task(&store, &t2).s("status"), "done");
    assert_eq!(approved.arr("logs").last().unwrap().s("message"), "人工验收通过！备注：LGTM");

    assert_eq!(
        respond_to_track(&mut store, &track_id, &json!({ "action": "nuke" })).unwrap_err(),
        "未知操作: nuke"
    );
    assert_eq!(respond_to_track(&mut store, "nope", &json!({})).unwrap_err(), "未找到计划条线");
}

#[test]
fn fork_then_restore_walks_the_version_chain() {
    let mut store = store();
    init_workspace(
        &mut store,
        &json!({
            "projectName": "Fork Project",
            "agents": [
                { "id": "agent-boss", "name": "Boss", "role": "master", "model": "m-1" },
                { "id": "agent-spark", "name": "Spark", "role": "sub", "tier": "balanced", "status": "idle" },
            ],
            "tracks": [{
                "id": "track-1", "epicId": "epic-1", "code": "T1", "title": "Original",
                "description": "First try", "version": 1, "lineageId": "lin-1", "status": "running",
                "pendingPrompt": { "id": "p" },
            }],
            "tasks": [
                { "id": "task-b", "trackId": "track-1", "title": "Second", "detail": "d2", "assignedAgentId": "agent-spark", "status": "running", "progress": 30, "order": 2 },
                { "id": "task-a", "trackId": "track-1", "title": "First", "detail": "d1", "assignedAgentId": "agent-spark", "status": "done", "progress": 100, "order": 1 },
            ],
        }),
    )
    .unwrap();

    assert_eq!(fork_track(&mut store, "nope", &json!({})).unwrap_err(), "未找到目标计划条线");
    let v2 = fork_track(
        &mut store,
        "track-1",
        &json!({
            "title": "Original v2",
            "description": "Forked for version testing",
            "changeReason": "Testing fork lifecycle",
            "tasks": [{ "title": "Forked Subtask", "detail": "Subtask in v2", "assignedAgentId": "agent-spark" }],
        }),
    )
    .unwrap();
    assert_eq!(v2.at("version"), &json!(2));
    assert_eq!(v2.s("status"), "running");
    assert_eq!(v2.s("supersedesTrackId"), "track-1");
    assert_eq!(v2.s("code"), "T1");
    assert_eq!(v2.s("modifiedBy"), "Boss (主控 · m-1)");
    let v2_id = v2.s("id").to_string();

    let v1 = track(&store, "track-1");
    assert_eq!(v1.s("status"), "superseded");
    assert_eq!(v1.s("supersededByTrackId"), v2_id);
    assert!(v1.get("pendingPrompt").is_none());
    assert_eq!(task(&store, "task-b").s("status"), "cancelled");
    assert_eq!(task(&store, "task-b").s("outputSummary"), "随 v1 条线作废而终止");
    assert_eq!(task(&store, "task-a").s("status"), "done");
    let rev = &store.state.arr("revisions")[0];
    assert_eq!(rev.at("addedTasks"), &json!(["Forked Subtask"]));
    assert_eq!(rev.at("removedTasks"), &json!(["Second", "First"]));
    assert_eq!(rev.at("keptTasks"), &json!([]));
    assert_eq!(rev.at("oldVersion"), &json!(1));
    assert_eq!(store.state.arr("notifications")[0].s("title"), "Boss 汇报：T1 已分叉为 v2");

    assert_eq!(restore_track(&mut store, "nope").unwrap_err(), "未找到要恢复的历史条线");
    let v3 = restore_track(&mut store, "track-1").unwrap();
    assert_eq!(v3.at("version"), &json!(3));
    assert_eq!(v3.s("status"), "running");
    assert_eq!(v3.s("title"), "Original (已恢复自 v1)");
    assert_eq!(v3.s("description"), "First try");
    assert_eq!(v3.s("modifiedBy"), "人工恢复操作");
    let v2_after = track(&store, &v2_id);
    assert_eq!(v2_after.s("status"), "superseded");
    assert_eq!(v2_after.s("supersededByTrackId"), v3.s("id"));

    // Restored tasks come back in their original order, first one running.
    let restored: Vec<&Value> =
        store.state.arr("tasks").iter().filter(|t| t.s("trackId") == v3.s("id")).collect();
    assert_eq!(restored.len(), 2);
    assert_eq!(restored[0].s("title"), "First");
    assert_eq!(restored[0].s("status"), "running");
    assert_eq!(restored[1].s("title"), "Second");
    assert_eq!(restored[1].s("status"), "todo");

    // Restoring again does not stack the suffix.
    let v4 = restore_track(&mut store, v3.s("id")).unwrap();
    assert_eq!(v4.s("title"), "Original (已恢复自 v3)");
    assert_eq!(v4.at("version"), &json!(4));
}

#[test]
fn export_markdown_lists_org_roadmap_and_quotas() {
    let mut store = store();
    basic_plan(&mut store);
    store.state.set(
        "modelQuotas",
        json!([{ "model": "claude-fable-5-2", "provider": "Anthropic", "remainingPct": 80, "remainingLabel": "80%" }]),
    );
    let md = export_workspace_markdown(&store.state);
    assert!(md.starts_with("# Ship the Rust backend\n\n- 整体进度：**3%**（有效子任务 3 个）\n- 导出时间："));
    assert!(md.contains("- **Master**: Claude Code（主控 · 规划与调度）· 模型 `claude-fable-5-2` · 状态 `working`"));
    assert!(md.contains("- **部门：复审验收**（review）— 复审验收（由 Claude Code 实时调度）\n  - Reviewer（协作成员 · 复审）"));
    assert!(md.contains("### M1 Ship the Rust backend\n> 由 Claude Code 通过 MCP 实时同步\n"));
    assert!(md.contains("#### E1.1 Ship the Rust backend\n目标：共拆解 3 个执行步骤\n"));
    assert!(md.contains("- **T1 Ship the Rust backend** [running]\n  - 说明：来源：Claude Code\n"));
    assert!(md.contains("  - [running] Port the store (10% · @Claude Code)\n"));
    assert!(md.contains("  - [pending] Review (0% · @Reviewer)\n"));
    assert!(md.contains("| claude-fable-5-2 | Anthropic | 80% (80%) | 0 | 0 | - |"));
    assert!(md.ends_with("\n"));

    let empty = export_workspace_markdown(&json!({}));
    assert!(empty.starts_with("# VibePlan Workspace\n"));
    assert!(empty.contains("- 暂无模型额度数据"));
}

#[test]
fn concurrent_main_threads_keep_their_own_master_and_subs() {
    let mut store = store();
    let a = quick_start_plan(
        &mut store,
        &json!({
            "replaceWorkspace": true,
            "projectName": "Multi-Thread Test",
            "planTitle": "Backend Auth Refactor",
            "sourceClient": "Claude Code",
            "sessionKey": "sess-key-backend",
            "sessionId": "claude-sid-aaa",
            "cwd": "/tmp/repo-backend",
            "master": { "name": "Claude Code", "model": "claude-opus-4-6" },
            "steps": [
                { "title": "Refactor JWT middleware" },
                { "title": "Review auth edge cases", "dept": "review", "agent": "Sub-Auth" },
            ],
        }),
    )
    .unwrap();
    // A second window of the same client, without replaceWorkspace: must not wipe thread A.
    let b = quick_start_plan(
        &mut store,
        &json!({
            "planTitle": "Frontend Sidebar Polish",
            "sourceClient": "Claude Code",
            "sessionKey": "sess-key-frontend",
            "sessionId": "claude-sid-bbb",
            "cwd": "/tmp/repo-frontend",
            "master": { "name": "Claude Code", "model": "claude-opus-4-6" },
            "steps": [
                { "title": "Polish dock tabs" },
                { "title": "Run UI smoke tests", "dept": "review", "agent": "Sub-UI" },
            ],
        }),
    )
    .unwrap();
    let (track_a, track_b) = (a.at("track").s("id"), b.at("track").s("id"));
    assert_ne!(track_a, track_b);
    assert_eq!(b.s("projectName"), "Multi-Thread Test");
    assert_eq!(b.at("track").s("code"), "T2");

    let active = store.state.arr("tracks").iter().filter(|t| t.s("status") != "superseded").count();
    assert_eq!(active, 2);
    let m = masters(&store);
    assert_eq!(m.len(), 2);
    assert_eq!(m[1].s("name"), "Claude Code · repo-frontend");
    assert_eq!(m[1].s("id"), "agent-master-claude-code-repo-frontend");
    assert_eq!(m[1].s("avatarColor"), "#8b5cf6");
    let sub = |name: &str| store.state.arr("agents").iter().find(|a| a.s("name") == name).unwrap();
    assert_eq!(sub("Sub-Auth").s("ownerMasterId"), m[0].s("id"));
    assert_eq!(sub("Sub-UI").s("ownerMasterId"), m[1].s("id"));
    assert_eq!(sub("Sub-Auth").s("lifecycle"), "active");
    assert_eq!(sub("Sub-Auth").s("lastActiveTrackId"), track_a);
    assert_eq!(sub("Sub-UI").s("lastActiveTrackId"), track_b);
    assert_eq!(store.state.arr("milestones").len(), 2);

    // The same window starting its next segment reuses its master and closes its idle sub.
    let b2 = quick_start_plan(
        &mut store,
        &json!({
            "planTitle": "Frontend follow-up",
            "sourceClient": "Claude Code",
            "sessionKey": "sess-key-frontend",
            "steps": [{ "title": "Tidy up" }],
        }),
    )
    .unwrap();
    assert_eq!(masters(&store).len(), 2);
    assert_eq!(b2.at("track").s("ownerAgentId"), "agent-master-claude-code-repo-frontend");
    let sub = |name: &str| store.state.arr("agents").iter().find(|a| a.s("name") == name).unwrap();
    assert_eq!(sub("Sub-UI").s("lifecycle"), "closed");
    assert_eq!(sub("Sub-Auth").s("lifecycle"), "active");
    assert_eq!(store.state.arr("tracks").len(), 3);
}

/// What `session-sync` leaves behind for one auto-discovered session.
fn seed_auto_session(store: &mut Store, sid: &str, name: &str, cwd: &str) {
    let short: String = sid.chars().filter(|c| c.is_ascii_alphanumeric()).take(10).collect();
    let state = &mut store.state;
    if state.arr("milestones").is_empty() {
        state.arr_mut("milestones").push(json!({ "id": "ms-auto", "code": "M1", "title": "自动同步主线", "order": 1, "status": "active" }));
        state.arr_mut("epics").push(json!({ "id": "epic-auto", "milestoneId": "ms-auto", "code": "E1", "title": "多端并发会话", "order": 1 }));
    }
    let code = format!("T{}", state.arr("tracks").len() + 1);
    state.arr_mut("agents").push(json!({
        "id": format!("agent-auto-claude-{short}"),
        "name": name,
        "role": "master",
        "title": "Claude 自动同步主控",
        "tier": "architect",
        "model": "claude-opus-4-6",
        "status": "working",
        "lifecycle": "active",
        "sessionId": sid,
        "sessionKey": format!("auto:{sid}"),
        "cwd": cwd,
        "avatarColor": "#a855f7",
        "autoSynced": true,
    }));
    state.arr_mut("tracks").push(json!({
        "id": format!("track-auto-{short}"),
        "epicId": "epic-auto",
        "lineageId": format!("lineage-auto-{short}"),
        "version": 1,
        "code": code,
        "title": "Some chat title",
        "description": "自动发现的 claude 实时会话（无需手动调用 MCP）",
        "status": "running",
        "ownerAgentId": format!("agent-auto-claude-{short}"),
        "sessionId": sid,
        "sessionKey": format!("auto:{sid}"),
        "cwd": cwd,
        "autoSynced": true,
        "createdAt": "2026-12-12T00:00:00.000Z",
        "updatedAt": "2026-12-12T00:00:00.000Z",
        "logs": [],
    }));
    state.arr_mut("tasks").push(json!({
        "id": format!("task-auto-{short}-1"),
        "trackId": format!("track-auto-{short}"),
        "title": "当前会话执行中",
        "detail": "当前会话执行中",
        "status": "running",
        "progress": 55,
        "assignedAgentId": format!("agent-auto-claude-{short}"),
        "order": 1,
    }));
}

#[test]
fn quick_start_adopts_the_auto_synced_track_of_the_same_session() {
    let mut store = store();
    seed_auto_session(&mut store, "sid-aaa-111", "Claude · backend", "/tmp/repo-backend");
    seed_auto_session(&mut store, "sid-bbb-222", "Claude · frontend", "/tmp/repo-frontend");
    let agents_before = store.state.arr("agents").len();
    let sibling_before = track(&store, "track-auto-sidbbb222").clone();
    let sibling_tasks_before: Vec<Value> = store
        .state
        .arr("tasks")
        .iter()
        .filter(|t| t.s("trackId") == "track-auto-sidbbb222")
        .cloned()
        .collect();

    let out = quick_start_plan(
        &mut store,
        &json!({
            "planTitle": "Backend Auth Refactor",
            "planSummary": "Refactor then review",
            "sourceClient": "Claude Code",
            "sessionKey": "mcp:backend",
            "sessionId": "sid-aaa-111",
            "cwd": "/tmp/repo-backend",
            "master": { "name": "Claude Code", "model": "claude-fable-5-2" },
            "steps": [
                { "title": "Refactor JWT middleware" },
                { "title": "Review auth edge cases", "dept": "review", "agent": "Sub-Auth" },
            ],
        }),
    )
    .unwrap();

    // Same track, same master: no second main thread for the conversation.
    assert_eq!(out.at("track").s("id"), "track-auto-sidaaa111");
    assert_eq!(store.state.arr("tracks").len(), 2);
    assert_eq!(masters(&store).len(), 3, "seed master + the two session masters");
    assert_eq!(store.state.arr("agents").len(), agents_before + 1, "only Sub-Auth is new");
    assert_eq!(store.state.arr("milestones").len(), 1);
    assert_eq!(store.state.arr("epics").len(), 1);

    let adopted = track(&store, "track-auto-sidaaa111");
    assert_eq!(adopted.s("title"), "Backend Auth Refactor");
    assert_eq!(adopted.s("description"), "Refactor then review");
    assert_eq!(adopted.at("autoSynced"), &json!(false));
    assert_eq!(adopted.s("sessionId"), "sid-aaa-111");
    assert_eq!(adopted.s("sessionKey"), "mcp:backend");
    assert_eq!(adopted.s("ownerAgentId"), "agent-auto-claude-sidaaa111");
    assert_eq!(adopted.s("epicId"), "epic-auto");
    assert_eq!(adopted.s("code"), "T1");
    assert_eq!(adopted.s("status"), "running");
    assert_eq!(adopted.s("createdAt"), "2026-12-12T00:00:00.000Z");
    assert_eq!(adopted.arr("logs").len(), 1);

    // Tasks are replaced by the submitted plan.
    let tasks: Vec<&Value> =
        store.state.arr("tasks").iter().filter(|t| t.s("trackId") == "track-auto-sidaaa111").collect();
    assert_eq!(tasks.len(), 2);
    assert_eq!(tasks[0].s("title"), "Refactor JWT middleware");
    assert_eq!(tasks[0].s("assignedAgentId"), "agent-auto-claude-sidaaa111");
    assert_eq!(out.arr("tasks").len(), 2);

    // The owner master takes the reported name / model and keeps its id and session.
    let master = store.state.arr("agents").iter().find(|a| a.s("id") == "agent-auto-claude-sidaaa111").unwrap();
    assert_eq!(master.s("name"), "Claude Code");
    assert_eq!(master.s("model"), "claude-fable-5-2");
    assert_eq!(master.s("sessionId"), "sid-aaa-111");
    assert_eq!(master.s("sessionKey"), "mcp:backend");
    assert_eq!(master.at("autoSynced"), &json!(false));
    let sub = store.state.arr("agents").iter().find(|a| a.s("name") == "Sub-Auth").unwrap();
    assert_eq!(sub.s("ownerMasterId"), "agent-auto-claude-sidaaa111");
    assert_eq!(tasks[1].s("assignedAgentId"), sub.s("id"));

    // The sibling main thread is untouched.
    assert_eq!(track(&store, "track-auto-sidbbb222"), &sibling_before);
    let sibling_tasks: Vec<Value> = store
        .state
        .arr("tasks")
        .iter()
        .filter(|t| t.s("trackId") == "track-auto-sidbbb222")
        .cloned()
        .collect();
    assert_eq!(sibling_tasks, sibling_tasks_before);
    let sibling_master =
        store.state.arr("agents").iter().find(|a| a.s("id") == "agent-auto-claude-sidbbb222").unwrap();
    assert_eq!(sibling_master.s("name"), "Claude · frontend");
    assert_eq!(sibling_master.at("autoSynced"), &json!(true));

    // The next plan of the same session is an ordinary new segment on the same master
    // (the track is no longer auto-synced, so it is not adopted a second time).
    let next = quick_start_plan(
        &mut store,
        &json!({
            "planTitle": "Second segment",
            "sourceClient": "Claude Code",
            "sessionKey": "mcp:backend",
            "sessionId": "sid-aaa-111",
            "steps": [{ "title": "More work" }],
        }),
    )
    .unwrap();
    assert_ne!(next.at("track").s("id"), "track-auto-sidaaa111");
    assert_eq!(next.at("track").s("ownerAgentId"), "agent-auto-claude-sidaaa111");
    assert_eq!(masters(&store).len(), 3);

    // The other session adopts its own track; with the name taken it gets disambiguated.
    let other = quick_start_plan(
        &mut store,
        &json!({
            "planTitle": "Frontend polish",
            "sourceClient": "Claude Code",
            "sessionId": "sid-bbb-222",
            "steps": [{ "title": "Polish" }],
        }),
    )
    .unwrap();
    assert_eq!(other.at("track").s("id"), "track-auto-sidbbb222");
    let other_master =
        store.state.arr("agents").iter().find(|a| a.s("id") == "agent-auto-claude-sidbbb222").unwrap();
    assert_eq!(other_master.s("name"), "Claude Code · repo-frontend");
    assert_eq!(other_master.s("model"), "claude-opus-4-6");
    assert_eq!(masters(&store).len(), 3);
}

#[test]
fn explicit_replace_still_rebuilds_the_workspace() {
    let mut store = store();
    seed_auto_session(&mut store, "sid-aaa-111", "Claude · backend", "/tmp/repo-backend");
    let out = quick_start_plan(
        &mut store,
        &json!({
            "replaceWorkspace": true,
            "planTitle": "Fresh start",
            "sourceClient": "Claude Code",
            "sessionId": "sid-aaa-111",
            "steps": [{ "title": "Go" }],
        }),
    )
    .unwrap();
    assert_ne!(out.at("track").s("id"), "track-auto-sidaaa111");
    assert_eq!(out.at("track").s("sessionId"), "sid-aaa-111");
    assert_eq!(store.state.arr("tracks").len(), 1);
    assert_eq!(masters(&store).len(), 1);
    assert_eq!(masters(&store)[0].s("sessionId"), "sid-aaa-111");
}

#[test]
fn alignment_gate_clarifies_before_creating_a_plan() {
    let shared = store().into_shared();
    assert_eq!(chat_with_master(&shared, &json!({})).unwrap_err(), "请输入与主控交流的内容");

    let first = chat_with_master(&shared, &json!({ "message": "我想开发一个自动归档旧任务的新功能" })).unwrap();
    assert_eq!(first.arr("messages").len(), 2);
    assert_eq!(first.at("pendingAlignment").s("status"), "clarifying");
    {
        let guard = shared.lock().unwrap();
        assert_eq!(guard.state.arr("tracks").len(), 0);
        let pending = guard.state.at("pendingAlignment");
        assert_eq!(pending.at("currentQuestionIdx"), &json!(0));
        assert_eq!(
            pending.s("plainRestatement"),
            "你的目标是让系统支持「自动归档旧」，用起来顺手直观，并且不影响现有功能的正常使用。"
        );
        let last = guard.state.arr("masterMessages").last().unwrap();
        assert!(last.s("content").contains("复述"));
        assert!(last.s("content").contains("先确认第 1/3 个问题"));
        assert_eq!(last.at("resolved"), &json!(false));
    }

    let second = chat_with_master(&shared, &json!({ "message": "按推荐方案" })).unwrap();
    assert_eq!(second.at("pendingAlignment").at("currentQuestionIdx"), &json!(1));
    {
        let guard = shared.lock().unwrap();
        assert_eq!(guard.state.arr("tracks").len(), 0);
        assert_eq!(guard.state.at("pendingAlignment").arr("answers").len(), 1);
        let msgs = guard.state.arr("masterMessages");
        assert!(msgs.last().unwrap().s("content").contains("接下来确认第 2/3 个不明确点"));
        // The first question was answered, so its decision card is resolved.
        assert_eq!(msgs[1].at("resolved"), &json!(true));
    }

    let done = chat_with_master(&shared, &json!({ "message": "全部明确，直接开始" })).unwrap();
    assert_eq!(done.at("alignmentConfirmed"), &json!(true));
    assert_eq!(done.at("usedLLM"), &json!(false));
    assert_eq!(done.at("epic").s("code"), "E1.1");
    assert_eq!(done.at("track").s("code"), "T1");
    {
        let guard = shared.lock().unwrap();
        assert!(guard.state.at("pendingAlignment").is_null());
        assert_eq!(guard.state.arr("tracks").len(), 1);
        assert_eq!(guard.state.arr("milestones").len(), 1);
        let tasks = guard.state.arr("tasks");
        assert_eq!(tasks.len(), 4);
        assert_eq!(tasks[0].s("status"), "running");
        assert_eq!(tasks[0].s("assignedAgentId"), "agent-master");
        assert_eq!(tasks[1].s("status"), "todo");
    }

    // Anything else falls back to the status report.
    let report = chat_with_master(&shared, &json!({ "message": "进展如何" })).unwrap();
    let text = report.arr("messages")[1].s("content").to_string();
    assert!(text.starts_with("当前共 1 条生效计划（另有 0 条已作废归档）：\n• T1「方案 v1："), "{text}");
    assert!(text.contains("（第 1/4 步 · 4%）：主控 Agent 正在做「核心数据模型与接口契约设计」"), "{text}");

    // "改计划" forks the running track.
    let forked = chat_with_master(&shared, &json!({ "message": "改计划：先做前端" })).unwrap();
    assert_eq!(forked.at("track").at("version"), &json!(2));
    assert!(forked.at("track").s("title").ends_with("（优化版）"));
    assert!(!forked.at("track").s("title").contains("方案 v1："));

    // Cancelling an alignment in progress.
    chat_with_master(&shared, &json!({ "message": "新增一个导出功能" })).unwrap();
    let cancelled = chat_with_master(&shared, &json!({ "message": "算了" })).unwrap();
    assert_eq!(cancelled.at("alignmentCancelled"), &json!(true));
    assert!(shared.lock().unwrap().state.at("pendingAlignment").is_null());
}

#[test]
fn chat_replies_to_pending_decisions_and_reviews() {
    let mut store = store();
    let plan = quick_start_plan(
        &mut store,
        &json!({ "planTitle": "Decide", "steps": [{ "title": "one" }] }),
    )
    .unwrap();
    let track_id = plan.at("track").s("id").to_string();
    let task_id = plan.arr("tasks")[0].s("id").to_string();
    report_task_progress(&mut store, &task_id, &json!({ "status": "blocked" })).unwrap();
    let shared = store.into_shared();

    // Explicit option on the track.
    let out = chat_with_master(
        &shared,
        &json!({ "trackId": track_id, "selectedOption": "方案 B", "message": "更稳" }),
    )
    .unwrap();
    let msgs = out.arr("messages");
    assert_eq!(msgs[1].s("content"), "收到，我已安排团队按「方案 B」继续推进 T1，有进展再向你汇报。");
    {
        let guard = shared.lock().unwrap();
        let all = guard.state.arr("masterMessages");
        let user = &all[all.len() - 2];
        assert_eq!(user.s("role"), "user");
        assert_eq!(user.s("content"), "方案 B（更稳）");
        assert_eq!(user.s("relatedTrackId"), track_id);
        assert_eq!(guard.state.arr("tracks")[0].s("status"), "running");
    }

    // Finish the task, then approve by plain words.
    report_task_progress(&mut shared.lock().unwrap(), &task_id, &json!({ "status": "done" })).unwrap();
    // Words written in a session's own chat are for that session, never a shortcut for this one.
    {
        let mut guard = shared.lock().unwrap();
        guard.state.arr_mut("tracks").push(json!({
            "id": "track-session", "title": "S", "status": "running",
            "sessionId": "no-such-session-for-tests"
        }));
    }
    std::env::set_var("VIBEPLAN_DISABLE_WAKE", "1");
    let _ = chat_with_master(&shared, &json!({ "trackId": "track-session", "message": "b认为通过了" }));
    assert_eq!(shared.lock().unwrap().state.arr("tracks")[0].s("status"), "review_ready");

    let out = chat_with_master(&shared, &json!({ "message": "验收通过" })).unwrap();
    assert_eq!(out.arr("messages")[1].s("content"), "收到，T1「Decide」已验收通过。");
    assert_eq!(shared.lock().unwrap().state.arr("tracks")[0].s("status"), "done");

    assert_eq!(
        chat_with_master(&shared, &json!({ "trackId": "nope", "action": "approve" })).unwrap_err(),
        "未找到计划条线"
    );
}

#[test]
fn workspace_init_reports_org_and_clear() {
    let mut store = store();
    assert_eq!(init_workspace(&mut store, &json!(null)).unwrap_err(), "初始化载荷必须为 JSON 对象");
    assert_eq!(init_workspace(&mut store, &json!({ "projectName": " " })).unwrap_err(), "缺少有效的 projectName");
    assert_eq!(
        init_workspace(&mut store, &json!({ "projectName": "P", "tasks": {} })).unwrap_err(),
        "字段 tasks 必须为数组"
    );
    let state = init_workspace(
        &mut store,
        &json!({
            "projectName": "Isolated E2E Project",
            "simulationRunning": true,
            "llmConfig": { "enabled": true, "models": { "fast": "tiny" } },
            "milestones": [{ "id": "ms-1", "title": "M1 Core", "order": 1 }],
            "epics": [{ "id": "epic-1", "milestoneId": "ms-1", "title": "Epic", "order": 1 }],
            "tracks": [{ "id": "track-1", "epicId": "epic-1", "code": "E1", "title": "Primary", "status": "running" }],
            "tasks": [{ "id": "task-1", "trackId": "track-1", "title": "Verify", "status": "running", "progress": 20, "order": 1 }],
        }),
    )
    .unwrap();
    assert_eq!(state.s("projectName"), "Isolated E2E Project");
    assert!(state.get("simulationRunning").is_none());
    assert_eq!(state.arr("tracks")[0].at("logs"), &json!([]));
    assert_eq!(state.arr("agents").len(), 1, "agents are kept when the payload has none");
    assert_eq!(state.at("llmConfig").at("enabled"), &json!(true));
    assert_eq!(state.at("llmConfig").s("baseUrl"), "https://api.openai.com/v1");
    assert_eq!(state.at("llmConfig").at("models"), &json!({ "flagship": "", "balanced": "", "fast": "tiny" }));
    let keys: Vec<&str> = state.as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(
        keys,
        [
            "projectName", "llmConfig", "modelQuotas", "agents", "departments", "commChannels",
            "milestones", "epics", "tracks", "tasks", "revisions", "masterMessages", "notifications"
        ]
    );

    // Master report + toast.
    assert_eq!(post_master_report(&mut store, &json!({})).unwrap_err(), "汇报内容 content 不能为空");
    assert_eq!(
        post_master_report(&mut store, &json!({ "content": "x", "kind": "shout" })).unwrap_err(),
        "无效的汇报类型: shout"
    );
    assert_eq!(
        post_master_report(&mut store, &json!({ "content": "x", "options": [1] })).unwrap_err(),
        "options 必须为字符串数组"
    );
    let msg = post_master_report(
        &mut store,
        &json!({ "content": " E2E Master status report payload ", "kind": "report", "relatedTrackId": "track-1", "pushToast": true }),
    )
    .unwrap();
    assert_eq!(msg.s("role"), "master");
    assert_eq!(msg.s("content"), "E2E Master status report payload");
    assert_eq!(msg.s("relatedTrackId"), "track-1");
    assert!(msg.get("resolved").is_none());
    assert_eq!(store.state.arr("notifications")[0].s("title"), "主控 Agent 进度汇报");
    let decision = post_master_report(&mut store, &json!({ "content": "pick", "kind": "decision", "options": ["a", "b"] })).unwrap();
    assert_eq!(decision.at("resolved"), &json!(false));
    let keys: Vec<&str> = decision.as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(keys, ["id", "timestamp", "role", "kind", "content", "options", "resolved"]);

    // Departments, channels, agent placement.
    assert_eq!(create_department(&mut store, &json!({})).unwrap_err(), "请输入部门名称");
    let dept = create_department(
        &mut store,
        &json!({ "name": "QA Automation Dept", "kind": "review", "color": "#10b981", "description": " unit " }),
    )
    .unwrap();
    assert_eq!(dept.s("kind"), "review");
    assert_eq!(dept.s("description"), "unit");
    assert_eq!(create_comm_channel(&mut store, &json!({ "fromId": "a" })).unwrap_err(), "请选择源节点与目标节点");
    let ch = create_comm_channel(
        &mut store,
        &json!({ "fromId": "agent-spark", "toId": "agent-master", "direction": "two_way", "rule": "E2E" }),
    )
    .unwrap();
    assert_eq!(ch.s("direction"), "two_way");
    assert_eq!(ch.at("enabled"), &json!(true));
    let toggled = toggle_comm_channel(&mut store, ch.s("id")).unwrap();
    assert_eq!(toggled.at("enabled"), &json!(false));
    assert_eq!(toggle_comm_channel(&mut store, "nope").unwrap_err(), "未找到沟通渠道");

    let life = update_sub_agent_lifecycle(
        &mut store,
        &json!({ "trackId": "track-1", "addAgent": { "name": "Checker", "dept": "review" } }),
    )
    .unwrap();
    assert_eq!(life.at("ok"), &json!(true));
    let checker = life.arr("agents").iter().find(|a| a.s("name") == "Checker").unwrap().clone();
    assert_eq!(checker.s("ownerMasterId"), "agent-master");
    assert_eq!(checker.s("lastActiveTrackId"), "track-1");
    assert_eq!(checker.s("tier"), "fast");
    let moved = update_agent_org(
        &mut store,
        checker.s("id"),
        &json!({ "departmentId": dept.s("id"), "title": " Lead QA ", "tier": "flagship", "reportsToAgentId": null }),
    )
    .unwrap();
    assert_eq!(moved.s("departmentId"), dept.s("id"));
    assert_eq!(moved.s("avatarColor"), "#10b981");
    assert_eq!(moved.s("title"), "Lead QA");
    assert_eq!(moved.s("tier"), "flagship");
    assert!(moved.get("reportsToAgentId").is_none());
    assert_eq!(update_agent_org(&mut store, "nope", &json!({})).unwrap_err(), "未找到目标 Agent");
    let closed = update_sub_agent_lifecycle(&mut store, &json!({ "closeAgents": ["CHECKER"] })).unwrap();
    assert_eq!(closed.arr("agents").iter().find(|a| a.s("name") == "Checker").unwrap().s("lifecycle"), "closed");

    // Adding a task to a track.
    assert_eq!(add_task_to_track(&mut store, "nope", &json!({})).unwrap_err(), "未找到条线: nope");
    assert_eq!(add_task_to_track(&mut store, "track-1", &json!({})).unwrap_err(), "title 不能为空");
    let added = add_task_to_track(&mut store, "track-1", &json!({ "title": "Extra", "agent": "checker" })).unwrap();
    assert_eq!(added.at("task").at("order"), &json!(2));
    assert_eq!(added.at("task").s("status"), "pending");
    assert_eq!(added.at("task").s("detail"), "Extra");
    assert_eq!(added.at("task").s("assignedAgentId"), checker.s("id"));
    assert_eq!(added.at("track").s("status"), "running");

    assert_eq!(delete_comm_channel(&mut store, ch.s("id")).unwrap(), json!({ "deleted": ch.s("id") }));
    let settings = update_settings(&mut store, &json!({ "apiKey": "k", "models": { "flagship": "big" } })).unwrap();
    assert_eq!(settings.s("apiKey"), "k");
    assert_eq!(settings.at("models"), &json!({ "flagship": "big", "balanced": "", "fast": "tiny" }));

    let cleared = clear_workspace(&mut store).unwrap();
    assert_eq!(cleared.s("projectName"), "等待主控同步当前计划");
    assert_eq!(cleared.arr("agents").len(), 1);
    assert_eq!(cleared.arr("agents")[0].s("id"), "agent-master");
    assert_eq!(cleared.arr("tracks").len(), 0);
    assert!(cleared.get("simulationRunning").is_none());
    assert_eq!(cleared.at("llmConfig").s("apiKey"), "k");
}

#[test]
fn provider_rate_limit_headers_become_a_quota() {
    let mut store = store();
    assert!(!capture_provider_rate_limit_headers(&mut store, "gpt-x", &json!({})));
    assert!(capture_provider_rate_limit_headers(
        &mut store,
        "gpt-x",
        &json!({ "x-ratelimit-remaining-tokens": "45000", "x-ratelimit-limit-tokens": "90000", "x-ratelimit-reset-tokens": "6m0s" }),
    ));
    let q = &store.state.arr("modelQuotas")[0];
    assert_eq!(q.at("remainingPct"), &json!(50));
    assert_eq!(q.s("remainingLabel"), "45K / 90K tok");
    assert_eq!(q.s("resetLabel"), "6m0s");
    store.consume_model_quota("gpt-x", 2.0, 18000.0);
    assert!(capture_provider_rate_limit_headers(
        &mut store,
        "gpt-x",
        &json!({ "anthropic-ratelimit-tokens-remaining": "9000", "anthropic-ratelimit-tokens-limit": "90000" }),
    ));
    let q = &store.state.arr("modelQuotas")[0];
    assert_eq!(store.state.arr("modelQuotas").len(), 1);
    assert_eq!(q.at("remainingPct"), &json!(10));
    assert_eq!(q.at("usageLastHourTokens"), &json!(18000));
    assert_eq!(q.at("usageLastHourCalls"), &json!(1));
    assert_eq!(q.s("resetLabel"), "按供应商窗口重置");
}

/// One-shot OpenAI-compatible endpoint on a local port; returns the base URL and the request it saw.
fn fake_llm(reply_content: &str) -> (String, std::thread::JoinHandle<String>) {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let body = json!({ "choices": [{ "message": { "content": reply_content } }] }).to_string();
    let handle = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        let mut seen: Vec<u8> = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            let n = stream.read(&mut buf).unwrap_or(0);
            if n == 0 {
                break;
            }
            seen.extend_from_slice(&buf[..n]);
            let text = String::from_utf8_lossy(&seen).to_string();
            if let Some(head_end) = text.find("\r\n\r\n") {
                let length = text[..head_end]
                    .lines()
                    .find_map(|l| l.to_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap_or(0)))
                    .unwrap_or(0);
                if seen.len() >= head_end + 4 + length {
                    break;
                }
            }
        }
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nx-ratelimit-remaining-tokens: 30000\r\nx-ratelimit-limit-tokens: 120000\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let _ = stream.write_all(response.as_bytes());
        String::from_utf8_lossy(&seen).to_string()
    });
    (format!("http://127.0.0.1:{port}/v1/"), handle)
}

#[test]
fn feature_plan_can_come_from_the_llm_endpoint() {
    let plan = json!({
        "epicTitle": "归档",
        "epicGoal": "自动归档旧任务",
        "trackTitle": "方案 v1：定时归档",
        "trackDescription": "cron",
        "tasks": [{ "title": "写定时器", "detail": "每天跑", "tier": "fast" }, { "detail": "无标题" }],
    });
    let (base_url, server) = fake_llm(&format!("```json\n{plan}\n```"));
    let mut store = store();
    update_settings(
        &mut store,
        &json!({ "enabled": true, "baseUrl": base_url, "apiKey": "test-key", "models": { "flagship": "gpt-test" } }),
    )
    .unwrap();
    let shared = store.into_shared();

    chat_with_master(&shared, &json!({ "message": "新增自动归档功能" })).unwrap();
    let done = chat_with_master(&shared, &json!({ "message": "跳过追问，直接开始" })).unwrap();
    let request = server.join().expect("server thread");

    assert!(request.starts_with("POST /v1/chat/completions "), "{request}");
    assert!(request.to_lowercase().contains("authorization: bearer test-key"), "{request}");
    assert!(request.contains("\"model\":\"gpt-test\""), "{request}");
    assert_eq!(done.at("usedLLM"), &json!(true));
    assert_eq!(done.at("track").s("title"), "方案 v1：定时归档");
    assert_eq!(done.at("epic").s("goal"), "自动归档旧任务");
    assert!(done.at("track").arr("logs")[0].s("message").contains("通过大模型需求拆解，生成大计划 E1.1 与执行条线 v1，共分配 2 个小计划。"));

    let guard = shared.lock().unwrap();
    let tasks = guard.state.arr("tasks");
    assert_eq!(tasks.len(), 2);
    assert_eq!(tasks[0].s("title"), "写定时器");
    assert_eq!(tasks[1].s("title"), "子任务 2");
    let quota = &guard.state.arr("modelQuotas")[0];
    assert_eq!(quota.s("model"), "gpt-test");
    assert_eq!(quota.at("remainingPct"), &json!(25));
    assert_eq!(quota.s("source"), "provider-header");
}

#[test]
fn feature_plan_falls_back_to_the_local_template_when_the_llm_fails() {
    let mut store = store();
    update_settings(
        &mut store,
        // Nothing listens on port 9 (discard); the connection is refused straight away.
        &json!({ "enabled": true, "baseUrl": "http://127.0.0.1:9/v1", "apiKey": "k" }),
    )
    .unwrap();
    let shared = store.into_shared();
    chat_with_master(&shared, &json!({ "message": "新增自动归档功能" })).unwrap();
    let done = chat_with_master(&shared, &json!({ "message": "确认开始" })).unwrap();
    assert_eq!(done.at("usedLLM"), &json!(false));
    assert_eq!(shared.lock().unwrap().state.arr("tasks").len(), 4);
}
