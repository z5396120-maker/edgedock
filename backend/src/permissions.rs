//! Permission requests answered from the board.
//!
//! Claude Code and Codex run `edgedock permission-hook <client>` when they are about to ask you
//! to allow a tool call. The hook hands the request to the running board, which shows it on the
//! session's bookmark with 允许 / 拒绝 (and, where Claude offers it, 以后都允许), and waits for your
//! answer. The app's own prompt is still there: when you answer it there first, the session's
//! log moves on and the request is withdrawn. With no board running, the hook steps aside at
//! once and the app asks you as usual.

use std::io::Read;
use std::path::Path;
use std::time::{Duration, Instant, SystemTime};

use serde_json::{json, Value};

use crate::util::V;
use crate::store::Store;

/// Longest a request waits on the board (Claude's and Codex's hook limit is 600 s).
const MAX_WAIT: Duration = Duration::from_secs(570);
/// Decided or withdrawn requests stay this long so the hook can collect the answer.
const KEEP_DONE_MS: i64 = 60_000;

fn file_mtime_ms(path: &str) -> Option<i64> {
    if path.is_empty() {
        return None;
    }
    let t = std::fs::metadata(path).ok()?.modified().ok()?;
    Some(t.duration_since(SystemTime::UNIX_EPOCH).ok()?.as_millis() as i64)
}

/// "npm test" / "src/App.tsx" / the MCP tool's arguments: what the tool is about to do.
fn detail_of(tool: &str, input: &Value) -> String {
    let pick = |k: &str| input.at(k).as_str().map(str::to_string);
    let text = pick("command")
        .or_else(|| pick("file_path"))
        .or_else(|| pick("notebook_path"))
        .or_else(|| pick("url"))
        .or_else(|| pick("pattern"))
        .unwrap_or_else(|| if input.is_object() && !tool.is_empty() { input.to_string() } else { String::new() });
    crate::util::take_chars(text.trim(), 600)
}

/// The words on Claude's own "don't ask again" choice, from what it would change.
fn always_label(suggestions: &Value) -> String {
    let list = suggestions.as_array().map(Vec::as_slice).unwrap_or(&[]);
    let session_only = list.iter().all(|s| s.s("destination") == "session");
    if list.iter().any(|s| s.s("type") == "setMode" && s.s("mode") == "acceptEdits") {
        return crate::util::tr("这个会话里改文件都允许", "Allow all edits in this session").into();
    }
    let rule = list
        .iter()
        .flat_map(|s| s.arr("rules").iter())
        .map(|r| if r.s("ruleContent").is_empty() { r.s("toolName").to_string() } else { r.s("ruleContent").to_string() })
        .next();
    if crate::util::is_en() {
        let scope = if session_only { " in this session" } else { " from now on" };
        return match rule {
            Some(r) => format!("Always allow \"{}\"{scope}", crate::util::take_chars(&r, 24)),
            None => format!("Always allow{scope}"),
        };
    }
    let scope = if session_only { "这个会话里" } else { "以后" };
    match rule {
        Some(r) => format!("{scope}「{}」都允许", crate::util::take_chars(&r, 24)),
        None => format!("{scope}都允许"),
    }
}

fn requests(store: &mut Store) -> &mut Vec<Value> {
    if !store.state.at("permissionRequests").is_array() {
        store.state.set("permissionRequests", json!([]));
    }
    store.state.get_mut("permissionRequests").and_then(Value::as_array_mut).expect("array")
}

/// `POST /api/permissions`: `{ client, sessionId, toolName, toolInput, cwd, transcriptPath,
/// suggestions }` → `{ id }`.
pub fn create(store: &mut Store, body: &Value) -> Value {
    let id = crate::util::uid("perm");
    let suggestions = body.at("suggestions").clone();
    let can_always = body.s("client") == "claude" && suggestions.as_array().is_some_and(|a| !a.is_empty());
    let tool = body.s("toolName").to_string();
    let req = json!({
        "id": id,
        "client": body.s("client"),
        "sessionId": body.s("sessionId"),
        "tool": tool,
        "detail": detail_of(&tool, body.at("toolInput")),
        "cwd": body.s("cwd"),
        "transcriptPath": body.s("transcriptPath"),
        "canAlways": can_always,
        "alwaysLabel": if can_always { always_label(&suggestions) } else { String::new() },
        "suggestions": if can_always { suggestions } else { Value::Null },
        "status": "pending",
        "createdAt": crate::util::now_iso(),
        "createdMs": crate::util::now_ms(),
    });
    let mut req = req;
    // Claude's multiple-choice question also waits here: the board answers it with what you
    // picked or wrote, handed back as the tool's `answers`.
    if is_question(&req) {
        req.set("toolInput", body.at("toolInput").clone());
    }
    if !is_question(&req) {
        let raw = body.s("sessionId");
        let sid = if body.s("client") == "codex" { format!("codex-{raw}") } else { raw.to_string() };
        let detail = req.s("detail").to_string();
        crate::team::take_approval(&mut store.state, &id, &sid, &tool, body.at("toolInput"), &detail);
    }
    requests(store).push(req);
    mirror_to_agents(store);
    store.broadcast_state();
    json!({ "id": id })
}

fn is_question(req: &Value) -> bool {
    req.s("client") == "claude" && req.s("tool") == "AskUserQuestion"
}

/// `POST /api/permissions/decide`: `{ id, behavior: "allow" | "deny", always?, answers? }`.
/// `answers` (question text → answer) is how a waiting `AskUserQuestion` is answered.
pub fn decide(store: &mut Store, body: &Value) -> Result<Value, String> {
    let behavior = body.s("behavior");
    if behavior != "allow" && behavior != "deny" {
        return Err(crate::util::tr("behavior 只能是 allow 或 deny", "behavior must be allow or deny").into());
    }
    let id = body.s("id").to_string();
    let now = crate::util::now_ms();
    let req = requests(store)
        .iter_mut()
        .find(|r| r.s("id") == id)
        .ok_or_else(|| crate::util::tr("这个请求已经结束了", "This request has already ended").to_string())?;
    if req.s("status") != "pending" {
        return Err(crate::util::tr("这个请求已经在别处回答过了", "This request was already answered elsewhere").into());
    }
    let always = behavior == "allow" && body.t("always") && req.t("canAlways");
    let mut decision = json!({ "behavior": behavior, "always": always, "by": body.at("by").clone(), "reason": body.at("reason").clone() });
    if is_question(req) && behavior == "allow" {
        let answers = body.at("answers");
        if !answers.as_object().is_some_and(|a| !a.is_empty() && a.values().all(|v| v.as_str().is_some_and(|t| !t.trim().is_empty()))) {
            return Err(crate::util::tr("每个问题都要有回答", "Every question needs an answer").into());
        }
        let mut input = req.at("toolInput").clone();
        if !input.is_object() {
            input = json!({});
        }
        input.set("answers", answers.clone());
        decision.set("updatedInput", input);
    }
    req.set("status", "decided");
    req.set("decision", decision);
    req.set("doneMs", now);
    mirror_to_agents(store);
    store.broadcast_state();
    Ok(json!({ "ok": true }))
}

/// `GET /api/permissions/status?id=`: `{ status, decision? }`; `gone` when unknown.
pub fn status(store: &mut Store, id: &str) -> Value {
    match requests(store).iter().find(|r| r.s("id") == id) {
        Some(r) => json!({ "status": r.s("status"), "decision": r.at("decision").clone(), "suggestions": r.at("suggestions").clone() }),
        None => json!({ "status": "gone" }),
    }
}

/// `POST /api/permissions/withdraw`: the hook gave up (answered in the app, or timed out).
pub fn withdraw(store: &mut Store, id: &str) -> Value {
    let now = crate::util::now_ms();
    let mut changed = false;
    if let Some(r) = requests(store).iter_mut().find(|r| r.s("id") == id && r.s("status") == "pending") {
        r.set("status", "withdrawn");
        r.set("doneMs", now);
        changed = true;
    }
    if changed {
        mirror_to_agents(store);
        store.broadcast_state();
    }
    json!({ "ok": true })
}

/// Called with the session sync: a request whose session log has moved on was answered in the
/// app itself; finished ones are dropped after a while.
pub fn tidy(store: &mut Store) -> bool {
    let now = crate::util::now_ms();
    let mut changed = false;
    let list = requests(store);
    for r in list.iter_mut().filter(|r| r.s("status") == "pending") {
        let created = r.at("createdMs").as_i64().unwrap_or(now);
        let moved_on = file_mtime_ms(r.s("transcriptPath")).is_some_and(|m| m > created + 1500);
        if moved_on || now - created > MAX_WAIT.as_millis() as i64 + 30_000 {
            r.set("status", "withdrawn");
            r.set("doneMs", now);
            changed = true;
        }
    }
    let before = list.len();
    list.retain(|r| r.s("status") == "pending" || now - r.at("doneMs").as_i64().unwrap_or(now) < KEEP_DONE_MS);
    let changed = changed || list.len() != before;
    mirror_to_agents(store) || changed
}

/// The session's bookmark shows its oldest waiting request (`pendingApproval` with an `id`).
/// Codex sessions are `codex-<thread id>` on the board.
fn mirror_to_agents(store: &mut Store) -> bool {
    let mut pending: Vec<Value> = requests(store).iter().filter(|r| r.s("status") == "pending").cloned().collect();
    // Still with the team's lead: not yours to answer yet.
    pending.retain(|r| !crate::team::held_for_lead(&store.state, r.s("id")));
    let mut changed = false;
    for agent in store.state.arr_mut("agents") {
        let sid = agent.s("sessionId").to_string();
        if sid.is_empty() {
            continue;
        }
        let ours = |r: &&Value| {
            let rs = r.s("sessionId");
            !rs.is_empty() && (sid == rs || sid == format!("codex-{rs}"))
        };
        // A question waiting on the board: its card answers through this request.
        let question_id = pending.iter().filter(ours).find(|r| is_question(r)).map(|r| r.s("id").to_string());
        match question_id {
            Some(q) if agent.s("questionRequestId") != q => {
                agent.set("questionRequestId", q);
                changed = true;
            }
            None if agent.t("questionRequestId") => {
                agent.del("questionRequestId");
                changed = true;
            }
            _ => {}
        }
        let mine = pending.iter().filter(ours).find(|r| !is_question(r));
        let want = mine.map(|r| {
            json!({
                "provider": r.s("client"),
                "id": r.s("id"),
                "tool": r.s("tool"),
                "detail": r.s("detail"),
                "since": r.s("createdAt"),
                "canAlways": r.t("canAlways"),
                "alwaysLabel": r.s("alwaysLabel"),
            })
        });
        match want {
            Some(w) if agent.at("pendingApproval") != &w => {
                agent.set("pendingApproval", w);
                changed = true;
            }
            // Antigravity's own cards ("agy:…") come and go with its session, not from here.
            None if agent.at("pendingApproval").t("id") && !agent.at("pendingApproval").s("id").starts_with("agy:") => {
                agent.del("pendingApproval");
                changed = true;
            }
            _ => {}
        }
    }
    changed
}

/// A board restart forgets requests: their hooks have given up on it.
pub fn clear_on_start(store: &mut Store) {
    if store.state.at("permissionRequests").as_array().is_some_and(|a| !a.is_empty()) {
        store.state.set("permissionRequests", json!([]));
    }
    if store.state.at("teamApprovals").is_array() {
        store.state.set("teamApprovals", json!([]));
    }
}

/// Whether session `sid` is waiting for an answer from the user.
pub fn session_waits(state: &Value, sid: &str) -> bool {
    state.arr("permissionRequests").iter().any(|r| r.s("sessionId") == sid && r.s("status") == "pending")
}

/// Whether request `id` is still waiting for an answer.
pub fn is_pending(state: &Value, id: &str) -> bool {
    state.arr("permissionRequests").iter().any(|r| r.s("id") == id && r.s("status") == "pending")
}

// ── the hook ──

/// What the hook prints for a decision, in the client's own format.
fn hook_output(client: &str, decision: &Value, suggestions: &Value) -> Value {
    let mut d = json!({ "behavior": decision.s("behavior") });
    if decision.s("behavior") == "deny" {
        d["message"] = json!(if decision.s("by") == "lead" {
            crate::trf!("组长拒绝了这个操作。{}", "The team's lead denied this action. {}", decision.s("reason"))
        } else {
            crate::util::tr("用户在 EdgeDock 看板上拒绝了这个操作。", "The user denied this action on the EdgeDock board.").to_string()
        });
    } else if client == "claude" && decision.t("always") && suggestions.is_array() {
        d["updatedPermissions"] = suggestions.clone();
    }
    if client == "claude" && decision.at("updatedInput").is_object() {
        d["updatedInput"] = decision.at("updatedInput").clone();
    }
    json!({ "hookSpecificOutput": { "hookEventName": "PermissionRequest", "decision": d } })
}

/// `edgedock permission-hook claude|codex`: reads the hook input on stdin, prints a decision or
/// nothing (nothing = the app asks you itself). Never fails the tool call on its own trouble.
pub fn run_hook(args: &[String]) -> i32 {
    let client = match args.first().map(String::as_str) {
        Some("codex") => "codex",
        _ => "claude",
    };
    let mut raw = String::new();
    if std::io::stdin().read_to_string(&mut raw).is_err() {
        return 0;
    }
    let Ok(input) = serde_json::from_str::<Value>(&raw) else { return 0 };
    if let Some(out) = ask_board(client, &input) {
        println!("{out}");
    }
    0
}

fn ask_board(client: &str, input: &Value) -> Option<Value> {
    use crate::mcp::{decode_json_response, http_request};
    let base = std::env::var("EDGEDOCK_URL")
        .ok()
        .filter(|s| !s.is_empty())
        .map(|s| s.trim_end_matches('/').to_string())
        .unwrap_or_else(crate::util::board_url);
    // Only our own board: anything else on that port is left alone.
    let who = http_request("GET", &format!("{base}/api/whoami"), None, Duration::from_millis(600)).ok()?;
    let who = decode_json_response(who).ok()?;
    if who.s("app") != "edgedock" {
        return None;
    }
    let transcript = input.s("transcript_path").to_string();
    let body = json!({
        "client": client,
        "sessionId": input.s("session_id"),
        "toolName": input.s("tool_name"),
        "toolInput": input.at("tool_input").clone(),
        "cwd": input.s("cwd"),
        "transcriptPath": transcript,
        "suggestions": input.at("permission_suggestions").clone(),
    });
    let created = http_request("POST", &format!("{base}/api/permissions"), Some(&body.to_string()), Duration::from_secs(3)).ok()?;
    let id = decode_json_response(created).ok()?.s("id").to_string();
    if id.is_empty() {
        return None;
    }
    let started = Instant::now();
    let started_ms = crate::util::now_ms();
    let withdraw = || {
        let _ = http_request(
            "POST",
            &format!("{base}/api/permissions/withdraw"),
            Some(&json!({ "id": id }).to_string()),
            Duration::from_secs(2),
        );
    };
    let mut misses = 0;
    loop {
        std::thread::sleep(Duration::from_millis(400));
        // Answered in the app itself: its log moves on. Step aside.
        if file_mtime_ms(&transcript).is_some_and(|m| m > started_ms + 1500) && !Path::new(&transcript).as_os_str().is_empty() {
            withdraw();
            return None;
        }
        if started.elapsed() > MAX_WAIT {
            withdraw();
            return None;
        }
        let res = http_request("GET", &format!("{base}/api/permissions/status?id={id}"), None, Duration::from_secs(2))
            .ok()
            .and_then(|r| decode_json_response(r).ok());
        let Some(st) = res else {
            misses += 1;
            if misses > 10 {
                return None; // the board went away
            }
            continue;
        };
        misses = 0;
        match st.s("status") {
            "decided" => return Some(hook_output(client, st.at("decision"), st.at("suggestions"))),
            "pending" => continue,
            _ => return None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_flow() {
        let mut store = Store::in_memory(crate::store::create_seed_state());
        let id = create(
            &mut store,
            &json!({"client":"claude","sessionId":"s1","toolName":"Bash","toolInput":{"command":"npm test"},
                    "suggestions":[{"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"npm test"}],"behavior":"allow","destination":"localSettings"}]}),
        )
        .s("id")
        .to_string();
        let st = status(&mut store, &id);
        assert_eq!(st.s("status"), "pending");
        let req = &store.state.at("permissionRequests")[0];
        assert_eq!(req.s("detail"), "npm test");
        assert!(req.t("canAlways"));
        assert_eq!(req.s("alwaysLabel"), "以后「npm test」都允许");
        assert_eq!(
            always_label(&json!([{"type":"addDirectories","destination":"session"},{"type":"setMode","mode":"acceptEdits","destination":"session"}])),
            "这个会话里改文件都允许"
        );
        decide(&mut store, &json!({"id": id, "behavior":"allow","always":true})).unwrap();
        assert!(decide(&mut store, &json!({"id": id, "behavior":"deny"})).is_err());
        let st = status(&mut store, &id);
        let out = hook_output("claude", st.at("decision"), st.at("suggestions"));
        assert_eq!(out.at("hookSpecificOutput").at("decision").s("behavior"), "allow");
        assert!(out.at("hookSpecificOutput").at("decision").at("updatedPermissions").is_array());
        // Codex: never "always"; a deny carries a message.
        let codex = create(&mut store, &json!({"client":"codex","sessionId":"c1","toolName":"Bash","toolInput":{"command":"ls"},"suggestions":[{"x":1}]}));
        let cid = codex.s("id").to_string();
        assert!(!store.state.at("permissionRequests")[1].t("canAlways"));
        decide(&mut store, &json!({"id": cid, "behavior":"deny"})).unwrap();
        let out = hook_output("codex", status(&mut store, &cid).at("decision"), &Value::Null);
        assert_eq!(out.at("hookSpecificOutput").at("decision").s("behavior"), "deny");
        assert!(out.at("hookSpecificOutput").at("decision").t("message"));
        withdraw(&mut store, "nope");
        // Shown on the session's bookmark while it waits, gone once answered.
        store.state.arr_mut("agents").push(json!({"id":"a1","sessionId":"s9"}));
        store.state.arr_mut("agents").push(json!({"id":"a2","sessionId":"codex-c9"}));
        let p1 = create(&mut store, &json!({"client":"claude","sessionId":"s9","toolName":"Bash","toolInput":{"command":"ls"}}));
        create(&mut store, &json!({"client":"codex","sessionId":"c9","toolName":"Bash","toolInput":{"command":"pwd"}}));
        let agents = store.state.arr("agents").to_vec();
        let a1 = agents.iter().find(|a| a.s("id") == "a1").unwrap();
        let a2 = agents.iter().find(|a| a.s("id") == "a2").unwrap();
        assert_eq!(a1.at("pendingApproval").s("detail"), "ls");
        assert_eq!(a2.at("pendingApproval").s("provider"), "codex");
        decide(&mut store, &json!({"id": p1.s("id"), "behavior":"allow"})).unwrap();
        let a1 = store.state.arr("agents").iter().find(|a| a.s("id") == "a1").unwrap().clone();
        assert!(a1.at("pendingApproval").is_null());
    }

    #[test]
    fn question_answered_from_the_board() {
        let mut store = Store::in_memory(crate::store::create_seed_state());
        store.state.arr_mut("agents").push(json!({"id":"q1","sessionId":"sq"}));
        let input = json!({"questions":[{"question":"用哪种？","header":"方式","multiSelect":false,"options":[{"label":"A"},{"label":"B"}]}]});
        let id = create(&mut store, &json!({"client":"claude","sessionId":"sq","toolName":"AskUserQuestion","toolInput":input}))
            .s("id")
            .to_string();
        let agent = store.state.arr("agents").iter().find(|a| a.s("id") == "q1").unwrap().clone();
        assert_eq!(agent.s("questionRequestId"), id);
        assert!(agent.at("pendingApproval").is_null(), "a question is not shown as an approval");
        assert!(decide(&mut store, &json!({"id": id, "behavior":"allow"})).is_err(), "needs answers");
        assert!(decide(&mut store, &json!({"id": id, "behavior":"allow","answers":{"用哪种？":"  "}})).is_err());
        decide(&mut store, &json!({"id": id, "behavior":"allow","answers":{"用哪种？":"都不要，我自己写"}})).unwrap();
        let out = hook_output("claude", status(&mut store, &id).at("decision"), &Value::Null);
        let d = out.at("hookSpecificOutput").at("decision");
        assert_eq!(d.s("behavior"), "allow");
        assert_eq!(d.at("updatedInput").at("answers").s("用哪种？"), "都不要，我自己写");
        assert_eq!(d.at("updatedInput").at("questions"), input.at("questions"));
        let agent = store.state.arr("agents").iter().find(|a| a.s("id") == "q1").unwrap().clone();
        assert!(agent.at("questionRequestId").is_null());
    }
}
