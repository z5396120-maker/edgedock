//! Crews: the sessions that work in the same project folder right now (or on one team),
//! whichever app they run in. The rail shows a crew as one bookmark with a row of avatars.
//!
//! Each session can tell the board what role it has at the moment (`crewRoles`), and hand
//! things to another session of its crew (`/api/crew/send`); every hand-off is kept in
//! `crewEvents`, which the rail animates.
//!
//! State: `crewRoles: { <sessionId>: { role, doing, waitingOn, by, at } }`,
//! `crewEvents: [{ id, at, from, to, kind, label }]` (newest last, at most `MAX_EVENTS`).

use crate::store::{Shared, Store};
use crate::team::{deliver, provider_of, Spawner};
use crate::util::{now_iso, now_ms, parse_iso_ms, take_chars, uid, V};
use serde_json::{json, Map, Value};
use std::sync::MutexGuard;

/// A session that wrote nothing for this long is no longer part of its crew.
pub const ACTIVE_MS: i64 = 2 * 60 * 60 * 1000;
const MAX_EVENTS: usize = 100;
pub const KINDS: [&str; 3] = ["msg", "review", "report"];

fn lock(shared: &Shared) -> MutexGuard<'_, Store> {
    shared.lock().unwrap_or_else(|p| p.into_inner())
}

/// A session's own title. A session whose newest prompt was a message relayed by EdgeDock
/// gets that message as its title, which says nothing about the session: drop it.
fn own_title(title: &str) -> String {
    let t = title.trim();
    if t.starts_with("[EdgeDock") { String::new() } else { t.to_string() }
}

/// One session the board knows: its newest folder, when it last did anything, its title.
#[derive(Debug, Clone)]
pub struct Seat {
    pub sid: String,
    pub cwd: String,
    pub at: i64,
    pub title: String,
    pub busy: bool,
}

fn seats(state: &Value) -> Vec<Seat> {
    let mut out: Vec<Seat> = Vec::new();
    for t in state.arr("tracks") {
        let hs = t.at("harnessSession");
        let sid = t.opt_s("sessionId").or_else(|| hs.opt_s("sessionId")).unwrap_or("");
        if sid.is_empty() || t.s("status") == "superseded" {
            continue;
        }
        let cwd = hs.opt_s("cwd").or_else(|| t.opt_s("cwd")).unwrap_or("").trim_end_matches('/').to_string();
        let at = [hs.s("updatedAt"), t.s("updatedAt"), t.s("createdAt")]
            .iter()
            .filter_map(|s| parse_iso_ms(s))
            .max()
            .unwrap_or(0);
        let seat = Seat { sid: sid.to_string(), cwd, at, title: own_title(t.s("title")), busy: hs.s("status") == "busy" };
        match out.iter_mut().find(|s| s.sid == sid) {
            Some(s) if s.at < seat.at => {
                let keep_cwd = if seat.cwd.is_empty() { s.cwd.clone() } else { seat.cwd.clone() };
                *s = Seat { cwd: keep_cwd, ..seat };
            }
            Some(_) => {}
            None => out.push(seat),
        }
    }
    // The session's own last write and live state count too.
    for a in state.arr("agents") {
        let sid = a.s("sessionId");
        if let Some(s) = out.iter_mut().find(|s| !sid.is_empty() && s.sid == sid) {
            if let Some(ms) = parse_iso_ms(a.s("lastActivityAt")) {
                s.at = s.at.max(ms);
            }
            if matches!(a.s("status"), "working" | "waiting_human") {
                s.busy = true;
            }
        }
    }
    out
}

fn running_team_of<'a>(state: &'a Value, sid: &str) -> Option<&'a Value> {
    state.arr("teams").iter().find(|t| {
        t.s("status") == "running"
            && (t.at("lead").s("sessionId") == sid || t.arr("members").iter().any(|m| m.s("sessionId") == sid))
    })
}

fn team_sids(team: &Value) -> Vec<String> {
    std::iter::once(team.at("lead").s("sessionId").to_string())
        .chain(team.arr("members").iter().map(|m| m.s("sessionId").to_string()))
        .filter(|s| !s.is_empty())
        .collect()
}

/// The sessions you grouped with `sid` on the rail (`crewLinks`: session id → group id).
fn linked_sids(state: &Value, sid: &str) -> Vec<String> {
    let links = state.at("crewLinks");
    let Some(group) = links.get(sid).and_then(Value::as_str) else { return Vec::new() };
    links
        .as_object()
        .map(|m| m.iter().filter(|(k, v)| k.as_str() != sid && v.as_str() == Some(group)).map(|(k, _)| k.clone()).collect())
        .unwrap_or_default()
}

/// The sessions working with `sid` right now, `sid` first: its running team, the sessions you
/// grouped it with (active or not: you put them there), and every session active in the same
/// folder.
pub fn crew_of(state: &Value, sid: &str, now: i64) -> Vec<Seat> {
    let all = seats(state);
    let Some(me) = all.iter().find(|s| s.sid == sid).cloned() else { return Vec::new() };
    let active = |s: &Seat| s.busy || now - s.at < ACTIVE_MS;
    let mut out = vec![me.clone()];
    let team = running_team_of(state, sid).map(team_sids).unwrap_or_default();
    let linked = linked_sids(state, sid);
    for s in &all {
        if s.sid == sid {
            continue;
        }
        let same_team = team.contains(&s.sid);
        let same_folder = !me.cwd.is_empty() && s.cwd == me.cwd && active(s);
        if same_team || same_folder || linked.contains(&s.sid) {
            out.push(s.clone());
        }
    }
    out
}

/// Drops the sessions of `group` when fewer than two are left in it.
fn prune_group(links: &mut Map<String, Value>, group: &Value) {
    let left: Vec<String> = links.iter().filter(|(_, v)| *v == group).map(|(k, _)| k.clone()).collect();
    if left.len() < 2 {
        for k in left {
            links.shift_remove(&k);
        }
    }
}

/// `POST /api/crew/link`: `{ sessionId, with }` puts both sessions in one group (joining the one
/// `with` is in, else the one `sessionId` is in, else a new one). `{ sessionId, unlink: true }`
/// takes it out again; a group left with one session goes away.
pub fn link(shared: &Shared, body: &Value) -> Result<Value, String> {
    let mut store = lock(shared);
    let all = seats(&store.state);
    let known = |sid: &str| all.iter().any(|s| s.sid == sid);
    let me = body.s("sessionId").trim().to_string();
    if !known(&me) {
        return Err(crate::util::tr("看板上找不到这个会话", "This session isn't on the board").to_string());
    }
    let with = body.s("with").trim().to_string();
    if !body.t("unlink") && (with == me || !known(&with)) {
        return Err(crate::util::tr("要合并的会话不在看板上", "The other session isn't on the board").to_string());
    }
    let links = store.state.obj_mut("crewLinks");
    if body.t("unlink") {
        if let Some(group) = links.shift_remove(&me) {
            prune_group(links, &group);
        }
    } else {
        let group = links.get(&with).or_else(|| links.get(&me)).cloned().unwrap_or_else(|| json!(uid("crew")));
        if let Some(old) = links.get(&me).cloned().filter(|g| *g != group) {
            links.shift_remove(&me);
            prune_group(links, &old);
        }
        links.insert(me, group.clone());
        links.insert(with, group);
    }
    store.broadcast_state();
    Ok(json!({ "ok": true }))
}

/// The session a call comes from: its id when the board knows it, else the most recently
/// active session of that app in that folder.
fn resolve_caller(state: &Value, body: &Value) -> Option<String> {
    let all = seats(state);
    if let Some(sid) = body.opt_s("sessionId") {
        let sid = sid.trim();
        let codex = if sid.starts_with("codex-") { sid.to_string() } else { format!("codex-{sid}") };
        if let Some(s) = all.iter().find(|s| s.sid == sid || s.sid == codex) {
            return Some(s.sid.clone());
        }
    }
    let cwd = body.s("cwd").trim_end_matches('/');
    if cwd.is_empty() {
        return None;
    }
    let app = match body.s("sourceClient").to_ascii_lowercase() {
        c if c.contains("codex") => Some("codex"),
        c if c.contains("antigravity") || c.contains("gemini") || c.contains("agy") => Some("antigravity"),
        c if c.contains("claude") => Some("claude"),
        _ => None,
    };
    all.iter()
        .filter(|s| s.cwd == cwd && app.map_or(true, |a| provider_of(&s.sid) == a))
        .max_by_key(|s| s.at)
        .map(|s| s.sid.clone())
}

fn app_label(sid: &str) -> &'static str {
    match provider_of(sid) {
        "codex" => "Codex",
        "antigravity" => "Antigravity",
        _ => "Claude",
    }
}

fn describe(state: &Value, seat: &Seat) -> Value {
    let role = state.at("crewRoles").at(&seat.sid);
    json!({
        "sessionId": seat.sid,
        "app": app_label(&seat.sid),
        "title": take_chars(seat.title.trim(), 40),
        "role": role.at("role"),
        "doing": role.at("doing"),
        "waitingOn": role.at("waitingOn"),
        "busy": seat.busy,
    })
}

/// `POST /api/crew/list`: `{ sessionId? | cwd + sourceClient }` → who else works here.
pub fn list(shared: &Shared, body: &Value) -> Result<Value, String> {
    let store = lock(shared);
    let me = resolve_caller(&store.state, body)
        .ok_or_else(|| crate::util::tr("看板上找不到你这个会话", "This session isn't on the board").to_string())?;
    let crew = crew_of(&store.state, &me, now_ms());
    Ok(json!({
        "you": me,
        "others": crew.iter().skip(1).map(|s| describe(&store.state, s)).collect::<Vec<_>>(),
    }))
}

/// `POST /api/crew/role`: `{ sessionId | cwd + sourceClient, role, doing?, waitingOn?, by? }`.
/// `by` is "user" when the rail sets it; a role you set stays until the session reports a new one.
pub fn set_role(shared: &Shared, body: &Value) -> Result<Value, String> {
    let mut store = lock(shared);
    let me = resolve_caller(&store.state, body)
        .ok_or_else(|| crate::util::tr("看板上找不到这个会话", "This session isn't on the board").to_string())?;
    let role = take_chars(body.s("role").trim(), 12);
    let mut entry = Map::new();
    if role.is_empty() && !body.t("clear") {
        return Err(crate::util::tr("role 不能为空", "role can't be empty").to_string());
    }
    if !body.t("clear") {
        entry.insert("role".into(), json!(role));
        let doing = take_chars(body.s("doing").trim(), 40);
        if !doing.is_empty() {
            entry.insert("doing".into(), json!(doing));
        }
        let waiting = body.s("waitingOn").trim();
        if !waiting.is_empty() {
            entry.insert("waitingOn".into(), json!(resolve_caller(&store.state, &json!({ "sessionId": waiting })).unwrap_or_else(|| take_chars(waiting, 40))));
        }
        entry.insert("by".into(), json!(if body.s("by") == "user" { "user" } else { "agent" }));
        entry.insert("at".into(), json!(now_iso()));
    }
    let roles = store.state.obj_mut("crewRoles");
    if body.t("clear") {
        roles.shift_remove(&me);
    } else {
        roles.insert(me.clone(), Value::Object(entry));
    }
    store.broadcast_state();
    Ok(json!({ "ok": true, "sessionId": me }))
}

/// Notes one hand-off for the rail to animate.
pub fn record_event(store: &mut Store, from: &str, to: &str, kind: &str, label: &str) {
    let ev = json!({
        "id": uid("ce"), "at": now_iso(), "from": from, "to": to,
        "kind": if KINDS.contains(&kind) { kind } else { "msg" },
        "label": take_chars(label.split_whitespace().collect::<Vec<_>>().join(" ").trim(), 24),
    });
    let evs = store.state.arr_mut("crewEvents");
    evs.push(ev);
    let extra = evs.len().saturating_sub(MAX_EVENTS);
    evs.drain(..extra);
}

/// `POST /api/crew/send`: `{ sessionId | cwd + sourceClient (the sender), to, content, kind?, label? }`.
/// `to`: a session id of the same crew, or "all".
pub fn send(shared: &Shared, body: &Value) -> Result<Value, String> {
    send_with(shared, body, &Spawner::Real)
}

pub fn send_with(shared: &Shared, body: &Value, spawner: &Spawner) -> Result<Value, String> {
    let content = body.s("content").trim().to_string();
    if content.is_empty() {
        return Err(crate::util::tr("content 不能为空", "content can't be empty").to_string());
    }
    let kind = body.opt_s("kind").filter(|k| KINDS.contains(k)).unwrap_or("msg").to_string();
    let (me, targets, my_title) = {
        let store = lock(shared);
        let me = resolve_caller(&store.state, body)
            .ok_or_else(|| crate::util::tr("看板上找不到你这个会话", "This session isn't on the board").to_string())?;
        let crew = crew_of(&store.state, &me, now_ms());
        let to = body.s("to").trim();
        let targets: Vec<String> = if to.is_empty() || to == "all" {
            crew.iter().skip(1).map(|s| s.sid.clone()).collect()
        } else {
            let want = resolve_caller(&store.state, &json!({ "sessionId": to })).unwrap_or_else(|| to.to_string());
            if !crew.iter().skip(1).any(|s| s.sid == want) {
                return Err(crate::trf!(
                    "{to} 不在你这个项目里正在干活的会话中，先用 list 看看有谁",
                    "{to} isn't one of the sessions working in your project; call list first"
                ));
            }
            vec![want]
        };
        if targets.is_empty() {
            return Err(crate::util::tr("这个项目里现在没有别的会话", "No other session works in this project right now").to_string());
        }
        (me, targets, crew.first().map(|s| s.title.clone()).unwrap_or_default())
    };
    let what = match kind.as_str() {
        "review" => crate::util::tr("评审意见", "a review"),
        "report" => crate::util::tr("报告", "a report"),
        _ => crate::util::tr("消息", "a message"),
    };
    let title = take_chars(my_title.trim(), 30);
    let who = if title.is_empty() {
        app_label(&me).to_string()
    } else {
        crate::trf!("{}「{}」", "{} \"{}\"", app_label(&me), title)
    };
    let text = crate::trf!(
        "[EdgeDock · 同项目的 {}（{}）发来{}]\n{}\n\n（回复：edgedock_crew action \"send\"，to \"{}\"）",
        "[EdgeDock · {} ({}) in your project sent you {}]\n{}\n\n(Reply: edgedock_crew action \"send\", to \"{}\")",
        who,
        me,
        what,
        content,
        me
    );
    for sid in &targets {
        deliver(shared, sid, &text, spawner);
    }
    let label = body.opt_s("label").map(str::to_string).unwrap_or_else(|| content.clone());
    let mut store = lock(shared);
    let to = if targets.len() == 1 { targets[0].clone() } else { "all".to_string() };
    record_event(&mut store, &me, &to, &kind, &label);
    store.broadcast_state();
    Ok(json!({ "ok": true, "from": me, "delivered": targets }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::iso_from_ms;

    fn board() -> Shared {
        let now = iso_from_ms(now_ms());
        let old = iso_from_ms(now_ms() - ACTIVE_MS - 60_000);
        Store::in_memory(json!({
            "agents": [],
            "tracks": [
                {"id": "t1", "sessionId": "aaaa-1", "cwd": "/w/app", "title": "重构卡片", "updatedAt": now},
                {"id": "t2", "sessionId": "codex-bbbb", "cwd": "/w/app/", "title": "补测试", "updatedAt": now},
                {"id": "t3", "sessionId": "agy-cccc", "cwd": "/w/app", "title": "老会话", "updatedAt": old},
                {"id": "t4", "sessionId": "dddd-2", "cwd": "/w/other", "title": "别的项目", "updatedAt": now},
            ],
            "teams": [], "masterMessages": [],
        }))
        .into_shared()
    }

    #[test]
    fn linked_sessions_form_one_crew_until_unlinked() {
        let shared = board();
        link(&shared, &json!({ "sessionId": "aaaa-1", "with": "dddd-2" })).unwrap();
        let state = lock(&shared).state.clone();
        let ids: Vec<String> = crew_of(&state, "dddd-2", now_ms()).into_iter().map(|s| s.sid).collect();
        assert_eq!(ids, vec!["dddd-2", "aaaa-1"]);
        // An idle session you grouped yourself still counts.
        link(&shared, &json!({ "sessionId": "agy-cccc", "with": "dddd-2" })).unwrap();
        let state = lock(&shared).state.clone();
        assert_eq!(crew_of(&state, "dddd-2", now_ms()).len(), 3);
        link(&shared, &json!({ "sessionId": "agy-cccc", "unlink": true })).unwrap();
        link(&shared, &json!({ "sessionId": "aaaa-1", "unlink": true })).unwrap();
        let state = lock(&shared).state.clone();
        assert!(state.at("crewLinks").as_object().map_or(true, |m| m.is_empty()), "{:?}", state.at("crewLinks"));
        assert_eq!(crew_of(&state, "dddd-2", now_ms()).len(), 1);
        assert!(link(&shared, &json!({ "sessionId": "aaaa-1", "with": "nope" })).is_err());
    }

    #[test]
    fn a_crew_is_the_active_sessions_of_one_folder() {
        let shared = board();
        let state = lock(&shared).state.clone();
        let crew: Vec<String> = crew_of(&state, "aaaa-1", now_ms()).into_iter().map(|s| s.sid).collect();
        assert_eq!(crew, vec!["aaaa-1", "codex-bbbb"]);
        assert_eq!(crew_of(&state, "dddd-2", now_ms()).len(), 1);
    }

    #[test]
    fn a_caller_is_found_by_id_or_by_folder_and_app() {
        let shared = board();
        let state = lock(&shared).state.clone();
        assert_eq!(resolve_caller(&state, &json!({"sessionId": "bbbb"})).as_deref(), Some("codex-bbbb"));
        assert_eq!(resolve_caller(&state, &json!({"cwd": "/w/app", "sourceClient": "Codex"})).as_deref(), Some("codex-bbbb"));
        assert_eq!(resolve_caller(&state, &json!({"cwd": "/w/app", "sourceClient": "claude-code"})).as_deref(), Some("aaaa-1"));
        assert_eq!(resolve_caller(&state, &json!({"cwd": "/nowhere"})), None);
    }

    #[test]
    fn roles_are_kept_per_session_and_can_be_cleared() {
        let shared = board();
        set_role(&shared, &json!({"sessionId": "aaaa-1", "role": "评审", "doing": "看第 2 轮", "waitingOn": "bbbb"})).unwrap();
        let r = lock(&shared).state.at("crewRoles").at("aaaa-1").clone();
        assert_eq!(r.s("role"), "评审");
        assert_eq!(r.s("waitingOn"), "codex-bbbb");
        assert_eq!(r.s("by"), "agent");
        set_role(&shared, &json!({"sessionId": "aaaa-1", "clear": true})).unwrap();
        assert!(lock(&shared).state.at("crewRoles").get("aaaa-1").is_none());
        assert!(set_role(&shared, &json!({"sessionId": "aaaa-1", "role": " "})).is_err());
    }

    #[test]
    fn a_hand_off_reaches_the_crew_and_is_logged() {
        let shared = board();
        let res = send_with(&shared, &json!({"sessionId": "aaaa-1", "to": "codex-bbbb", "kind": "review", "content": "时间格式化重复了两次"}), &Spawner::Fake("x")).unwrap();
        assert_eq!(res.at("delivered"), &json!(["codex-bbbb"]));
        let st = lock(&shared).state.clone();
        let ev = st.arr("crewEvents").last().unwrap().clone();
        assert_eq!((ev.s("from"), ev.s("to"), ev.s("kind")), ("aaaa-1", "codex-bbbb", "review"));
        let sent = st.at("teamTestOutbox").arr("sent");
        assert_eq!(sent.len(), 1);
        assert!(sent[0].s("text").contains("aaaa-1"));
        // Sessions of another project, or gone quiet, are not reachable this way.
        assert!(send_with(&shared, &json!({"sessionId": "aaaa-1", "to": "dddd-2", "content": "hi"}), &Spawner::Fake("x")).is_err());
        assert!(send_with(&shared, &json!({"sessionId": "aaaa-1", "to": "agy-cccc", "content": "hi"}), &Spawner::Fake("x")).is_err());
    }
}
