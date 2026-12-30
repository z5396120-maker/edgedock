//! Teams: one session (the lead) pulls Codex / Claude / Antigravity in to work on the same task.
//!
//! Each member gets a session of its own, started through its own command line and then opened
//! in its own app. Members work in their own copy of the project (a git worktree) when the
//! project is a git repository, share one folder for notes, results and messages, and talk to
//! each other through the board (`/api/teams/send`), which hands each message to the target
//! session the same way the rail's chat does.
//!
//! State: `teams: [{ id, title, mode, status, cwd, sharedDir, isGit, lead: {provider, sessionId},
//! members: [{ id, provider, sessionId, status, cwd, branch, brief, error }], log, createdAt }]`.

use crate::store::{Shared, Store};
use crate::team_rules::Level;
use crate::util::{now_iso, take_chars, uid, V};
use serde_json::{json, Value};
use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::MutexGuard;
use std::time::Duration;

pub const MODES: [&str; 3] = ["split", "solo", "race"];

fn lock(shared: &Shared) -> MutexGuard<'_, Store> {
    shared.lock().unwrap_or_else(|p| p.into_inner())
}

fn label(provider: &str) -> &'static str {
    match provider {
        "codex" => "Codex",
        "antigravity" => "Antigravity",
        _ => "Claude",
    }
}

fn mode_label(mode: &str) -> &'static str {
    match mode {
        "solo" => crate::util::tr("各干各的", "each on their own part"),
        "race" => crate::util::tr("同题各做一遍，再讨论出最好的结果", "everyone does the whole task, then you discuss until you agree on the best result"),
        _ => crate::util::tr("分工合作", "split the work"),
    }
}

/// Provider of a board session id: `codex-…`, `agy-…`, else Claude.
pub fn provider_of(session_id: &str) -> &'static str {
    if session_id.starts_with("codex-") {
        "codex"
    } else if session_id.starts_with("agy-") {
        "antigravity"
    } else {
        "claude"
    }
}

fn normalize_provider(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "codex" | "gpt" | "openai" => Some("codex"),
        "claude" | "claude-code" | "anthropic" => Some("claude"),
        "antigravity" | "agy" | "gemini" => Some("antigravity"),
        _ => None,
    }
}

fn teams_root() -> PathBuf {
    crate::store::default_data_file().parent().map(Path::to_path_buf).unwrap_or_else(crate::util::data_dir).join("teams")
}

fn slug(s: &str) -> String {
    let out: String = s.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' }).collect();
    let out = out.split('-').filter(|p| !p.is_empty()).collect::<Vec<_>>().join("-");
    if out.is_empty() {
        "project".into()
    } else {
        take_chars(&out, 32).to_string()
    }
}

fn git(cwd: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git").arg("-C").arg(cwd).args(args).output().map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

/// The session the lead is: an explicit id, else the newest session of `sourceClient` in `cwd`,
/// else the newest session in `cwd`.
fn resolve_lead(state: &Value, body: &Value) -> Option<(String, String, String)> {
    let sessions = state.arr("harnessSessions");
    let tracks = state.arr("tracks");
    let pick = |sid: &str| -> Option<(String, String, String)> {
        let cwd = sessions
            .iter()
            .find(|s| s.s("sessionId") == sid)
            .and_then(|s| s.opt_s("cwd"))
            .or_else(|| tracks.iter().rev().find(|t| t.s("sessionId") == sid).and_then(|t| t.opt_s("cwd")))
            .unwrap_or("")
            .to_string();
        Some((sid.to_string(), provider_of(sid).to_string(), cwd))
    };
    if let Some(sid) = body.opt_s("leadSessionId") {
        return pick(sid);
    }
    let cwd = body.opt_s("cwd");
    let client = body.opt_s("sourceClient").and_then(normalize_provider);
    let mut candidates: Vec<&Value> = sessions
        .iter()
        .filter(|s| cwd.map_or(true, |c| s.s("cwd") == c))
        .filter(|s| client.map_or(true, |p| s.s("provider") == p))
        .collect();
    candidates.sort_by(|a, b| b.s("updatedAt").cmp(a.s("updatedAt")));
    if let Some(s) = candidates.first() {
        return pick(s.s("sessionId"));
    }
    let cwd = cwd?;
    tracks.iter().rev().find(|t| t.s("cwd") == cwd && t.t("sessionId")).and_then(|t| pick(t.s("sessionId")))
}

fn team_idx(state: &Value, team_id: &str) -> Option<usize> {
    state.arr("teams").iter().position(|t| t.s("id") == team_id)
}

fn log(store: &mut Store, team_id: &str, line: String) {
    if let Some(i) = team_idx(&store.state, team_id) {
        let entry = json!({ "at": now_iso(), "text": line });
        let log = store.state.arr_mut("teams")[i].arr_mut("log");
        log.push(entry);
        let len = log.len();
        if len > 200 {
            log.drain(0..len - 200);
        }
    }
}

fn append(path: &Path, text: &str) {
    use std::io::Write;
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = f.write_all(text.as_bytes());
    }
}

/// What a member is told when its session starts.
fn member_brief(team: &Value, member: &Value) -> String {
    let others: Vec<String> = std::iter::once(format!("lead ({})", label(team.at("lead").s("provider"))))
        .chain(
            team.arr("members")
                .iter()
                .filter(|m| m.s("id") != member.s("id"))
                .map(|m| format!("{} ({})", m.s("id"), label(m.s("provider")))),
        )
        .collect();
    let shared = team.s("sharedDir");
    let me = member.s("id");
    let copy = if team.t("isGit") {
        crate::trf!(
            "你在项目的独立副本里工作：{}（分支 {}）。只改这个副本，合并由组长和用户决定。",
            "You work in your own copy of the project: {} (branch {}). Change only this copy; the lead and the user decide what gets merged.",
            member.s("cwd"),
            member.s("branch")
        )
    } else {
        crate::trf!(
            "项目目录：{}。这个项目不是 git 仓库，大家改的是同一个文件夹：动手前先在 messages.md 说一声你要改哪些文件，别碰别人正在改的。",
            "Project folder: {}. It is not a git repository, so everyone edits the same folder: say in messages.md which files you are about to change, and leave files others are changing alone.",
            member.s("cwd")
        )
    };
    let mode_rule = match team.s("mode") {
        "solo" => crate::util::tr(
            "各干各的：专心做你这一份，需要别人配合时再发消息。",
            "Each on their own part: focus on yours and message others only when you need them.",
        ),
        "race" => crate::util::tr(
            "同题各做一遍：先独立把整个任务做完，结果写进你的 .md。然后读其他人的结果，用 send 给出具体的意见和改进，也根据别人的意见改进你的方案，一轮轮讨论直到大家对最好的结果达成一致，再由组长汇总。",
            "Everyone does the whole task: first do it on your own and write your result into your .md. Then read the others' results, send concrete critique and improvements, take theirs into your own, and keep discussing round after round until you all agree on the best result; the lead then sums it up.",
        ),
        _ => crate::util::tr(
            "分工合作：只做分给你的那部分，和别人的部分有接口或依赖时先用 send 商量好。",
            "Split the work: do only your part, and agree on interfaces or dependencies with the others through send first.",
        ),
    };
    let title = team.s("title");
    let provider = label(member.s("provider"));
    let mode = mode_label(team.s("mode"));
    let others = others.join(", ");
    let team_id = team.s("id");
    let brief = member.s("brief");
    crate::trf!(
        "[EdgeDock 协作组「{title}」· 你是组员 {me}（{provider}）]\n\
合作方式：{mode}。组里还有：{others}。\n\
{copy}\n\
公共文件夹（所有人可读写）：{shared}\n\
- brief.md：任务说明；messages.md：组内消息记录；{me}.md：只写你自己的进度和结论；产出文件放 outputs/。\n\
跟组里其他人说话：调用 MCP 工具 edgedock_team，action 填 \"send\"，teamId 填 \"{team_id}\"，from 填 \"{me}\"，to 填 \"lead\"、\"all\" 或组员名，content 写内容。收到的消息会直接出现在你的会话里，也记在 messages.md。\n\
{mode_rule}\n\
做完后：把结论写进 {me}.md，再 send 给 lead 一句话汇报。\n\n\
你的任务：\n{brief}",
        "[EdgeDock team \"{title}\" · you are member {me} ({provider})]\n\
How we work: {mode}. Also on the team: {others}.\n\
{copy}\n\
Shared folder (everyone reads and writes): {shared}\n\
- brief.md: the task; messages.md: the team's messages; {me}.md: your own progress and conclusions only; put output files in outputs/.\n\
To talk to the team, call the MCP tool edgedock_team with action \"send\", teamId \"{team_id}\", from \"{me}\", to \"lead\", \"all\" or a member's name, and content. Messages to you appear right in your session and are kept in messages.md.\n\
{mode_rule}\n\
When you are done: write your conclusions into {me}.md, then send the lead a one-line report.\n\n\
Your task:\n{brief}",
    )
}

/// What the lead is told once the members are on their way.
fn lead_note(team: &Value) -> String {
    let roster: Vec<String> = team
        .arr("members")
        .iter()
        .map(|m| {
            if team.t("isGit") {
                format!("- {} ({}): {} · {}", m.s("id"), label(m.s("provider")), m.s("branch"), m.s("cwd"))
            } else {
                format!("- {} ({})", m.s("id"), label(m.s("provider")))
            }
        })
        .collect();
    let race = if team.s("mode") == "race" {
        crate::util::tr(
            "大家各自做完后，组织互相点评、改进，直到对最好的结果达成一致；然后把最终结果汇总给用户。",
            "Once everyone is done, have them critique and improve each other's work until they agree on the best result, then give the user the final result.",
        )
    } else {
        crate::util::tr("组员做完会给你发消息；全部完成后把结果汇总给用户。", "Members message you when they are done; when all are, sum up the result for the user.")
    };
    crate::trf!(
        "[EdgeDock 协作组「{}」已开始 · 你是组长]\n组员：\n{}\n公共文件夹：{}（请先把任务说明写进 brief.md）\n给组员发消息：edgedock_team action \"send\"，teamId \"{}\"，from \"lead\"，to 组员名或 \"all\"。\n{}\n合并哪个分支由用户决定，不要自行合并。",
        "[EdgeDock team \"{}\" started · you are the lead]\nMembers:\n{}\nShared folder: {} (write the task into brief.md first)\nTo message members: edgedock_team action \"send\", teamId \"{}\", from \"lead\", to a member's name or \"all\".\n{}\nThe user decides which branch gets merged; do not merge on your own.",
        team.s("title"),
        roster.join("\n"),
        team.s("sharedDir"),
        team.s("id"),
        race
    ) + &crate::trf!(
        "\n\n组员需要批准的普通操作会先问你：edgedock_team action \"approve\"，teamId \"{}\"，requestId，behavior \"allow\" 或 \"deny\"。看清它要做什么再答，拿不准就拒绝并说明原因；删除、推送、项目外的文件等由用户决定。等组员时用 action \"wait\"，有新消息或请求会马上返回。",
        "\n\nOrdinary requests from members come to you first: edgedock_team action \"approve\", teamId \"{}\", requestId, behavior \"allow\" or \"deny\". Check what it is about to do; when unsure, deny and say why. Deleting, pushing, files outside the project and the like go to the user. While you wait for members use action \"wait\": it returns as soon as there is a message or a request.",
        team.s("id")
    ) + &rail_note(team)
}

/// Extra lines for a team the user started from the rail: the members are already working, and
/// the lead may be an older session without the team tool.
fn rail_note(team: &Value) -> String {
    if !team.t("fromRail") {
        return String::new();
    }
    let url = crate::util::board_url();
    let id = team.s("id");
    crate::trf!(
        "\n\n这个协作组是用户在 EdgeDock 侧栏点「拉人协作」开的，组员已经开工，目前只拿到了你这个会话最近的对话当背景。请你：1）把详细任务和分工写进 brief.md；2）给每个组员发消息，说清他具体做哪部分。\n如果你这里没有 edgedock_team 工具，发消息也可以 POST {url}/api/teams/send，JSON：{{\"teamId\":\"{id}\",\"from\":\"lead\",\"to\":\"组员名或 all\",\"content\":\"…\"}}。",
        "\n\nThe user started this team from the EdgeDock rail; the members are already working and so far have only your session's latest messages as background. Please: 1) write the full task and who does what into brief.md; 2) message each member with their exact part.\nIf you don't have the edgedock_team tool, you can also POST {url}/api/teams/send with JSON {{\"teamId\":\"{id}\",\"from\":\"lead\",\"to\":\"a member or all\",\"content\":\"…\"}}."
    )
}

/// `POST /api/teams/start`: `{ title, mode, members: [{provider, brief, model?, effort?,
/// permission?: ask|edits|auto}], leadSessionId? | sourceClient + cwd, openApps? }`. A member's
/// permission is the lead's own unless a lower one is asked for. Creates the team and starts each member in the background.
pub fn start_team(shared: &Shared, body: &Value) -> Result<Value, String> {
    start_team_with(shared, body, &Spawner::Real)
}

pub enum Spawner {
    Real,
    /// Tests: no process is started; each member gets this session id prefix.
    #[allow(dead_code)]
    Fake(&'static str),
}

pub fn start_team_with(shared: &Shared, body: &Value, spawner: &Spawner) -> Result<Value, String> {
    let title = body.opt_s("title").map(|t| take_chars(t.trim(), 60).to_string()).unwrap_or_default();
    if title.is_empty() {
        return Err(crate::util::tr("title 不能为空", "title is required").to_string());
    }
    let mode = body.opt_s("mode").filter(|m| MODES.contains(m)).unwrap_or("split").to_string();
    let wanted: Vec<(&'static str, String, Value)> = body
        .arr("members")
        .iter()
        .filter_map(|m| {
            let p = normalize_provider(m.s("provider"))?;
            let brief = m.s("brief").trim().to_string();
            let settings = json!({
                "model": m.opt_s("model").map(|s| take_chars(s.trim(), 80)),
                "effort": m.opt_s("effort").and_then(crate::team_rules::normalize_effort),
                "permission": m.opt_s("permission").map(str::to_string),
            });
            Some((p, brief, settings))
        })
        .collect();
    if wanted.is_empty() {
        return Err(crate::util::tr("members 至少要有一个（codex / claude / antigravity）", "members needs at least one of codex / claude / antigravity").to_string());
    }
    if wanted.iter().any(|(_, b, _)| b.is_empty()) {
        return Err(crate::util::tr("每个组员都要有 brief（交给它的任务）", "every member needs a brief (its task)").to_string());
    }

    let (lead_sid, lead_provider, lead_cwd) = {
        let store = lock(shared);
        resolve_lead(&store.state, body)
            .ok_or_else(|| crate::util::tr("找不到发起协作的会话：请传 leadSessionId，或 sourceClient 和 cwd", "Couldn't find the lead session: pass leadSessionId, or sourceClient and cwd").to_string())?
    };
    let cwd = body.opt_s("cwd").map(str::to_string).filter(|c| Path::new(c).is_dir()).unwrap_or(lead_cwd);
    if cwd.is_empty() || !Path::new(&cwd).is_dir() {
        return Err(crate::util::tr("找不到这个会话的项目文件夹", "Couldn't find this session's project folder").to_string());
    }

    let lead_level = match spawner {
        Spawner::Real => crate::session_sync::session_level(&lead_sid),
        Spawner::Fake(_) => Level::parse(body.s("fakeLeadLevel")),
    };

    let team_id = uid("team");
    let root = body.opt_s("teamsRoot").map(PathBuf::from).unwrap_or_else(teams_root).join(&team_id);
    let shared_dir = root.join("shared");
    fs::create_dir_all(shared_dir.join("outputs")).map_err(|e| e.to_string())?;
    let toplevel = git(Path::new(&cwd), &["rev-parse", "--show-toplevel"]).ok().filter(|t| !t.is_empty());
    let project = slug(Path::new(&cwd).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default().as_str());

    let mut members = Vec::new();
    let mut used: Vec<String> = Vec::new();
    for (provider, brief, settings) in &wanted {
        let permission = settings.opt_s("permission").map(Level::parse).unwrap_or(lead_level).min(lead_level);
        let mut id = provider.to_string();
        let mut n = 2;
        while used.contains(&id) {
            id = format!("{provider}-{n}");
            n += 1;
        }
        used.push(id.clone());
        let (member_cwd, branch) = match &toplevel {
            Some(top) => {
                let dir = root.join(format!("{project}-{id}"));
                let branch = format!("edgedock/{}/{id}", team_id.trim_start_matches("team-"));
                match git(Path::new(top), &["worktree", "add", "-b", &branch, &dir.to_string_lossy(), "HEAD"]) {
                    Ok(_) => {
                        // Keep the copy in the same subfolder the lead works in.
                        let rel = Path::new(&cwd).strip_prefix(top).map(Path::to_path_buf).unwrap_or_default();
                        (dir.join(rel).to_string_lossy().into_owned(), branch)
                    }
                    Err(e) => return Err(crate::trf!("没能给 {id} 建项目副本：{e}", "Couldn't make a project copy for {id}: {e}")),
                }
            }
            None => (cwd.clone(), String::new()),
        };
        members.push(json!({
            "id": id, "provider": provider, "sessionId": Value::Null, "status": "starting",
            "cwd": member_cwd, "branch": branch, "brief": brief,
            "model": settings.at("model").clone(), "effort": settings.at("effort").clone(), "permission": permission.name(),
            "note": if *provider == "antigravity" && permission < Level::Auto {
                crate::util::tr("Antigravity 没有逐步询问这一档：它在自己的副本里直接做，出了副本才问", "Antigravity can't ask at every step: it works freely in its own copy and asks beyond it")
            } else { "" },
        }));
    }

    let team = json!({
        "id": team_id, "title": title, "mode": mode, "status": "running",
        "cwd": cwd, "sharedDir": shared_dir.to_string_lossy(), "isGit": toplevel.is_some(),
        "lead": { "provider": lead_provider, "sessionId": lead_sid },
        "members": members, "log": [], "inbox": [], "createdAt": now_iso(),
        "openApps": body.at("openApps").as_bool().unwrap_or(true),
        "fromRail": body.at("fromRail").as_bool().unwrap_or(false),
    });
    let brief_md = crate::trf!(
        "# {}\n\n合作方式：{}\n\n（组长在这里写任务说明）\n",
        "# {}\n\nHow we work: {}\n\n(The lead writes the task here.)\n",
        title,
        mode_label(&mode)
    );
    let _ = fs::write(shared_dir.join("brief.md"), brief_md);
    let _ = fs::write(shared_dir.join("messages.md"), "");

    {
        let mut store = lock(shared);
        store.state.arr_mut("teams").push(team.clone());
        log(&mut store, &team_id, crate::trf!("协作组已建立，组长 {}", "Team created, lead {}", label(&lead_provider)));
        store.broadcast_state();
    }

    for member in team.arr("members") {
        let prompt = member_brief(&team, member);
        start_member(shared, &team_id, member, &prompt, &shared_dir, spawner);
    }

    // Tell the lead (in its own session) who is on the team and where things are.
    let note = lead_note(&team);
    deliver(shared, &lead_sid, &note, spawner);

    let store = lock(shared);
    Ok(json!({ "ok": true, "team": store.state.arr("teams")[team_idx(&store.state, &team_id).unwrap_or(0)].clone() }))
}

fn set_member(store: &mut Store, team_id: &str, member_id: &str, f: impl FnOnce(&mut Value)) {
    if let Some(i) = team_idx(&store.state, team_id) {
        if let Some(m) = store.state.arr_mut("teams")[i].arr_mut("members").iter_mut().find(|m| m.s("id") == member_id) {
            f(m);
        }
    }
}

/// A member's session is known: put it on the board as a session of its own (so it gets a
/// bookmark even when its command line has already exited) and open it in its app.
fn register_member_session(shared: &Shared, team_id: &str, member_id: &str, session_id: &str, open: bool) {
    let mut store = lock(shared);
    let Some(i) = team_idx(&store.state, team_id) else { return };
    let team = store.state.arr("teams")[i].clone();
    let Some(member) = team.arr("members").iter().find(|m| m.s("id") == member_id).cloned() else { return };
    set_member(&mut store, team_id, member_id, |m| {
        m.set("sessionId", session_id);
        m.set("status", "working");
    });
    let provider = member.s("provider");
    let full: String = session_id.chars().filter(char::is_ascii_alphanumeric).collect();
    let agent_id = format!("agent-auto-{provider}-{full}");
    let ts = now_iso();
    let name = format!("{} · {}", label(provider), take_chars(team.s("title"), 20));
    if !store.state.arr("agents").iter().any(|a| a.s("sessionId") == session_id && a.s("role") == "master") {
        store.state.arr_mut("agents").push(json!({
            "id": agent_id, "name": name, "role": "master",
            "title": crate::trf!("{} 协作组员", "{} team member", label(provider)),
            "tier": "architect", "model": match provider { "codex" => "gpt-5.4-codex", "antigravity" => "gemini-4-neon-high", _ => "claude-opus-4-6" },
            "status": "working", "lifecycle": "active", "sessionId": session_id, "sessionKey": format!("auto:{session_id}"),
            "cwd": member.s("cwd"), "avatarColor": match provider { "codex" => "#3b82f6", "antigravity" => "#10b981", _ => "#a855f7" },
            "autoSynced": true, "teamId": team_id, "createdAt": ts, "lastActivityAt": ts,
        }));
    }
    let owner = store
        .state
        .arr("agents")
        .iter()
        .find(|a| a.s("sessionId") == session_id && a.s("role") == "master")
        .map(|a| a.s("id").to_string())
        .unwrap_or(agent_id);
    if !store.state.arr("tracks").iter().any(|t| t.s("sessionId") == session_id) {
        let code = format!("T{}", store.state.arr("tracks").len() + 1);
        let epic = store.state.arr("epics").first().map(|e| e.at("id").clone()).unwrap_or(Value::Null);
        store.state.arr_mut("tracks").push(json!({
            "id": format!("track-auto-{full}"), "epicId": epic, "lineageId": format!("lineage-auto-{full}"), "version": 1,
            "code": code, "title": crate::trf!("{}（{}）", "{} ({})", take_chars(team.s("title"), 28), member_id),
            "description": crate::trf!("协作组「{}」的组员", "Member of team \"{}\"", team.s("title")),
            "status": "running", "ownerAgentId": owner, "sessionId": session_id, "sessionKey": format!("auto:{session_id}"),
            "cwd": member.s("cwd"), "autoSynced": true, "teamId": team_id, "createdAt": ts, "updatedAt": ts, "logs": [],
        }));
    }
    log(&mut store, team_id, crate::trf!("{member_id} 的会话已开始", "{member_id}'s session started"));
    store.broadcast_state();
    drop(store);
    if open {
        let (sid, lead) = (session_id.to_string(), team.at("lead").s("sessionId").to_string());
        std::thread::spawn(move || open_in_app(&sid, &lead));
    }
}

/// How long a request stays with the lead alone before it also shows up for the user.
const LEAD_ANSWER_MS: i64 = 25_000;
const JUDGE_MS: i64 = 5_000;

/// The running team and member a session belongs to.
fn membership<'a>(state: &'a Value, session_id: &str) -> Option<(&'a Value, &'a Value)> {
    if session_id.is_empty() {
        return None;
    }
    state.arr("teams").iter().rev().find_map(|t| t.arr("members").iter().find(|m| m.s("sessionId") == session_id).map(|m| (t, m)))
}

/// What a member's later turns run with: `{ permission, effort, model, sharedDir }`.
pub fn member_settings(state: &Value, session_id: &str) -> Option<Value> {
    let (team, m) = membership(state, session_id)?;
    Some(json!({ "permission": m.at("permission"), "effort": m.at("effort"), "model": m.at("model"), "sharedDir": team.at("sharedDir") }))
}

/// Registers a request a member is waiting on, so its lead is asked first. Returns whether it is
/// (still) with the lead, i.e. should not be shown to the user yet.
pub fn take_approval(state: &mut Value, id: &str, session_id: &str, tool: &str, input: &Value, detail: &str) -> bool {
    let now = crate::util::now_ms();
    if let Some(e) = state.arr_mut("teamApprovals").iter_mut().find(|e| e.s("id") == id) {
        e.set("seenMs", now);
        return held_for_lead(state, id);
    }
    let Some((team, member)) = membership(state, session_id).filter(|(t, _)| t.s("status") == "running") else { return false };
    // Too long to read through: the user's.
    let route = if input.to_string().len() > 6000 { "user" } else { "" };
    let entry = json!({
        "id": id, "teamId": team.s("id"), "memberId": member.s("id"), "tool": tool, "detail": detail,
        "input": if route.is_empty() { input.clone() } else { Value::Null },
        "createdMs": now, "seenMs": now, "route": route,
    });
    state.arr_mut("teamApprovals").push(entry);
    held_for_lead(state, id)
}

pub fn held_for_lead(state: &Value, id: &str) -> bool {
    let now = crate::util::now_ms();
    state.arr("teamApprovals").iter().find(|e| e.s("id") == id).is_some_and(|e| {
        let age = now - e.at("createdMs").as_i64().unwrap_or(0);
        match e.s("route") {
            "" => age < JUDGE_MS,
            "lead" => age < LEAD_ANSWER_MS,
            // Answered: hide it until the app's own record moves on.
            "answered" => age < LEAD_ANSWER_MS,
            _ => false,
        }
    })
}

fn lead_may(state: &Value, entry: &Value, level: Level) -> bool {
    let Some(team) = team_idx(state, entry.s("teamId")).map(|i| &state.arr("teams")[i]) else { return false };
    let Some(member) = team.arr("members").iter().find(|m| m.s("id") == entry.s("memberId")) else { return false };
    let cwd = member.s("cwd");
    // The member's own copy counts, down from its top folder; the lead's project does not.
    crate::team_rules::lead_may_decide(level, entry.s("tool"), entry.at("input"), cwd, &[cwd, team.s("sharedDir")])
}

/// Runs a few times a second: hands new requests to the lead, drops answered ones, and notices
/// when members inside the Antigravity app have finished.
pub fn tend(shared: &Shared) {
    let now = crate::util::now_ms();
    let fresh: Vec<Value> = {
        let mut store = lock(shared);
        let state = &mut store.state;
        if !state.arr("teamApprovals").is_empty() {
            let gone: Vec<String> = state
                .arr("teamApprovals")
                .iter()
                .filter(|e| if e.s("id").starts_with("agy:") { now - e.at("seenMs").as_i64().unwrap_or(0) > 15_000 } else { !crate::permissions::is_pending(state, e.s("id")) })
                .map(|e| e.s("id").to_string())
                .collect();
            state.arr_mut("teamApprovals").retain(|e| !gone.iter().any(|g| g == e.s("id")));
        }
        let finished: Vec<(String, String)> = state
            .arr("teams")
            .iter()
            .filter(|t| t.s("status") == "running")
            .flat_map(|t| t.arr("members").iter().map(move |m| (t, m)))
            .filter(|(_, m)| m.t("viaApp") && m.s("status") == "working" && now - m.at("startedMs").as_i64().unwrap_or(now) > 10_000)
            .filter(|(_, m)| state.arr("harnessSessions").iter().any(|s| s.s("sessionId") == m.s("sessionId") && s.s("status") == "idle"))
            .map(|(t, m)| (t.s("id").to_string(), m.s("id").to_string()))
            .collect();
        for (team_id, member_id) in &finished {
            set_member(&mut store, team_id, member_id, |m| m.set("status", "idle"));
            log(&mut store, team_id, crate::trf!("{member_id} 第一轮已完成", "{member_id} finished its first turn"));
        }
        if !finished.is_empty() {
            store.broadcast_state();
        }
        store.state.arr("teamApprovals").iter().filter(|e| e.s("route").is_empty()).cloned().collect()
    };
    for entry in fresh {
        // Talking to its team only goes to this board; Claude and Codex members may from the start,
        // Antigravity asks each time.
        let team_talk = ["send", "wait", "status"].iter().any(|a| entry.at("input").s("mcp") == format!("edgedock/edgedock_team#{a}"));
        if team_talk && entry.s("id").starts_with("agy:") {
            let answered = crate::session_sync::answer_antigravity_permission(entry.s("id"), true).is_ok();
            let mut store = lock(shared);
            if let Some(e) = store.state.arr_mut("teamApprovals").iter_mut().find(|e| e.s("id") == entry.s("id")) {
                e.set("route", if answered { "answered" } else { "user" });
            }
            continue;
        }
        let Some((team, lead_sid)) = ({
            let store = lock(shared);
            team_idx(&store.state, entry.s("teamId")).map(|i| {
                let t = store.state.arr("teams")[i].clone();
                let sid = t.at("lead").s("sessionId").to_string();
                (t, sid)
            })
        }) else {
            continue;
        };
        let level = crate::session_sync::session_level(&lead_sid);
        // A Claude session that skips all permission prompts takes no outside messages: it only
        // hears of requests while it waits for them.
        let deaf = provider_of(&lead_sid) == "claude"
            && crate::session_sync::claude_desktop_permission_mode(&lead_sid).as_deref() == Some("bypassPermissions");
        let listening = now - team.at("leadWaitingMs").as_i64().unwrap_or(0) < 60_000;
        let to_lead = {
            let mut store = lock(shared);
            let to_lead = lead_may(&store.state, &entry, level) && (!deaf || listening);
            if let Some(e) = store.state.arr_mut("teamApprovals").iter_mut().find(|e| e.s("id") == entry.s("id")) {
                e.set("route", if to_lead { "lead" } else { "user" });
            }
            to_lead
        };
        let waiting_now = now - team.at("leadWaitingMs").as_i64().unwrap_or(0) < 3_000;
        if to_lead && !deaf && !waiting_now {
            let text = crate::trf!(
                "[EdgeDock 协作组「{}」· {} 请求批准]\n工具：{}\n内容：{}\n\n请用 edgedock_team action \"approve\"，teamId \"{}\"，requestId \"{}\"，behavior \"allow\" 或 \"deny\" 回答。",
                "[EdgeDock team \"{}\" · {} asks for approval]\nTool: {}\nAction: {}\n\nAnswer with edgedock_team action \"approve\", teamId \"{}\", requestId \"{}\", behavior \"allow\" or \"deny\".",
                team.s("title"),
                entry.s("memberId"),
                entry.s("tool"),
                entry.s("detail"),
                team.s("id"),
                entry.s("id")
            );
            deliver(shared, &lead_sid, &text, &Spawner::Real);
        }
    }
}

/// `POST /api/teams/approve`: `{ teamId, requestId, behavior, reason?, sessionId?, cwd? }`, from
/// the lead. Only requests the lead may decide; the rest stay with the user.
pub fn approve(shared: &Shared, body: &Value) -> Result<Value, String> {
    let behavior = body.s("behavior");
    if behavior != "allow" && behavior != "deny" {
        return Err(crate::util::tr("behavior 只能是 allow 或 deny", "behavior must be allow or deny").into());
    }
    let (entry, team) = {
        let store = lock(shared);
        let entry = store
            .state
            .arr("teamApprovals")
            .iter()
            .find(|e| e.s("id") == body.s("requestId") && e.s("teamId") == body.s("teamId"))
            .cloned()
            .ok_or_else(|| crate::util::tr("这个请求已经结束了", "This request has already ended").to_string())?;
        let team = team_idx(&store.state, entry.s("teamId")).map(|i| store.state.arr("teams")[i].clone()).unwrap_or(Value::Null);
        (entry, team)
    };
    let lead_sid = team.at("lead").s("sessionId");
    let not_lead = || crate::util::tr("只有组长能批准组员的请求", "Only the team's lead can answer a member's request").to_string();
    if body.opt_s("sessionId").is_some_and(|s| s != lead_sid) {
        return Err(not_lead());
    }
    if body.opt_s("cwd").is_some_and(|c| c != team.s("cwd") && team.arr("members").iter().any(|m| m.s("cwd") == c)) {
        return Err(not_lead());
    }
    // Saying no is always fine; saying yes only within what the lead itself may do.
    if behavior == "allow" {
        let level = match body.opt_s("fakeLeadLevel").filter(|_| cfg!(test)) {
            Some(l) => Level::parse(l),
            None => crate::session_sync::session_level(lead_sid),
        };
        let mut store = lock(shared);
        if !lead_may(&store.state, &entry, level) {
            if let Some(e) = store.state.arr_mut("teamApprovals").iter_mut().find(|e| e.s("id") == entry.s("id")) {
                e.set("route", "user");
            }
            return Err(crate::util::tr("这个操作要由用户在 EdgeDock 侧栏决定，已经转给用户", "This one is the user's to decide; it is now on the EdgeDock rail").to_string());
        }
    }
    let id = entry.s("id");
    if id.starts_with("agy:") {
        crate::session_sync::answer_antigravity_permission(id, behavior == "allow")?;
    } else {
        crate::permissions::decide(&mut lock(shared), &json!({ "id": id, "behavior": behavior, "by": "lead", "reason": body.at("reason").clone() }))?;
    }
    let mut store = lock(shared);
    store.state.arr_mut("teamApprovals").retain(|e| e.s("id") != id);
    let what = take_chars(entry.s("detail"), 80);
    let who = entry.s("memberId");
    let line = if behavior == "allow" {
        crate::trf!("组长允许了 {who}：{what}", "The lead allowed {who}: {what}")
    } else {
        crate::trf!("组长拒绝了 {who}：{what}", "The lead denied {who}: {what}")
    };
    log(&mut store, entry.s("teamId"), line);
    store.broadcast_state();
    Ok(json!({ "ok": true }))
}

/// `POST /api/teams/news`: `{ teamId, sessionId?, cwd?, waitMs? }`. New messages for the caller
/// and, for the lead, requests to answer. Waits until there is something, or everyone is done.
pub fn news(shared: &Shared, body: &Value) -> Result<Value, String> {
    let team_id = body.s("teamId");
    let until = std::time::Instant::now() + Duration::from_millis(body.at("waitMs").as_u64().unwrap_or(0).min(45_000));
    loop {
        {
            let mut store = lock(shared);
            let i = team_idx(&store.state, team_id).ok_or_else(|| crate::trf!("找不到协作组 {team_id}", "No team {team_id}"))?;
            let team = store.state.arr("teams")[i].clone();
            let me = team
                .arr("members")
                .iter()
                .find(|m| match body.opt_s("sessionId") {
                    Some(sid) => m.s("sessionId") == sid,
                    None => body.opt_s("cwd").is_some_and(|c| c == m.s("cwd") && c != team.s("cwd")),
                })
                .map(|m| m.s("id").to_string())
                .unwrap_or_else(|| "lead".to_string());
            let lead = me == "lead";
            if lead {
                store.state.arr_mut("teams")[i].set("leadWaitingMs", crate::util::now_ms());
            }
            let messages: Vec<Value> = team.arr("inbox").iter().filter(|m| m.s("to") == me).cloned().collect();
            let requests: Vec<Value> = store
                .state
                .arr("teamApprovals")
                .iter()
                .filter(|e| lead && e.s("teamId") == team_id && e.s("route") == "lead")
                .map(|e| json!({ "requestId": e.at("id"), "member": e.at("memberId"), "tool": e.at("tool"), "detail": e.at("detail") }))
                .collect();
            let members: Vec<Value> = team
                .arr("members")
                .iter()
                .map(|m| {
                    let busy = store.state.arr("harnessSessions").iter().any(|s| s.s("sessionId") == m.s("sessionId") && s.t("sessionId") && s.s("status") == "busy");
                    let status = if busy { "working" } else { m.s("status") };
                    json!({ "id": m.at("id"), "status": status, "error": m.at("error") })
                })
                .collect();
            let working = members.iter().any(|m| matches!(m.s("status"), "starting" | "working"));
            if !messages.is_empty() || !requests.is_empty() || !working || std::time::Instant::now() >= until {
                if !messages.is_empty() {
                    store.state.arr_mut("teams")[i].arr_mut("inbox").retain(|m| m.s("to") != me);
                }
                let messages: Vec<Value> = messages.iter().map(|m| json!({ "from": m.at("from"), "content": m.at("content") })).collect();
                return Ok(json!({ "messages": messages, "requests": requests, "members": members, "allIdle": !working }));
            }
        }
        std::thread::sleep(Duration::from_millis(300));
    }
}

fn front_app() -> Option<String> {
    let asn = Command::new("/usr/bin/lsappinfo").arg("front").output().ok()?;
    let asn = String::from_utf8_lossy(&asn.stdout).trim().to_string();
    let info = Command::new("/usr/bin/lsappinfo").args(["info", "-only", "bundleid", &asn]).output().ok()?;
    let text = String::from_utf8_lossy(&info.stdout).into_owned();
    text.split('"').find(|p| p.contains('.') && !p.contains(' ')).map(str::to_string)
}

/// Shows the session in its own app without taking the user away from what they are doing.
/// Claude only lists a session once it has opened it, and both Claude and Codex come to the front
/// for that: put the lead's session back in its window and the user's app back in front after.
fn open_in_app(session_id: &str, lead_sid: &str) {
    let provider = provider_of(session_id);
    if matches!(provider, "claude" | "codex") {
        let own_app = if provider == "claude" { "com.anthropic.claudefordesktop" } else { "com.openai.codex" };
        // Its window can only be put back when the lead's session is what belongs there. Otherwise
        // wait until the user is in some other app, rather than swap the session under their eyes.
        if provider_of(lead_sid) != provider {
            let give_up = std::time::Instant::now() + Duration::from_secs(1800);
            while front_app().as_deref() == Some(own_app) {
                if std::time::Instant::now() > give_up {
                    return;
                }
                std::thread::sleep(Duration::from_secs(2));
            }
        }
        static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(|p| p.into_inner());
        let Some(url) = crate::session_sync::native_open_url(session_id) else { return };
        let before = front_app();
        let _ = Command::new("/usr/bin/open").args(["-g", &url]).status();
        for _ in 0..if provider == "claude" { 40 } else { 6 } {
            std::thread::sleep(Duration::from_millis(200));
            if provider == "claude" && crate::session_sync::claude_desktop_permission_mode(session_id).is_some() {
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(300));
        let lead_in_app = provider == "codex" || crate::session_sync::claude_desktop_permission_mode(lead_sid).is_some();
        if provider_of(lead_sid) == provider && lead_in_app {
            if let Some(url) = crate::session_sync::native_open_url(lead_sid) {
                let _ = Command::new("/usr/bin/open").args(["-g", &url]).status();
                std::thread::sleep(Duration::from_millis(500));
            }
        }
        if let Some(app) = before.filter(|a| a != own_app) {
            let _ = Command::new("/usr/bin/open").args(["-b", &app]).status();
        }
        return;
    }
    if session_id.starts_with("agy-") {
        let _ = Command::new("/usr/bin/open").args(["-g", "-b", "com.google.antigravity"]).status();
    } else if let Some(url) = crate::session_sync::native_open_url(session_id) {
        let _ = Command::new("/usr/bin/open").args(["-g", &url]).status();
    }
}

fn find_bin(provider: &str) -> Option<String> {
    let home = std::env::var("HOME").unwrap_or_default();
    match provider {
        "codex" => crate::session_sync::find_agent_cli(
            &["codex"],
            &[
                "/Applications/ChatGPT.app/Contents/Resources/codex-cli/CodexCLI.app/Contents/MacOS/codex".to_string(),
                "/Applications/Codex.app/Contents/Resources/codex".to_string(),
            ],
        ),
        "antigravity" => crate::session_sync::find_agent_cli(&["agy"], &[format!("{home}/.local/bin/agy")]),
        _ => crate::session_sync::find_claude_bin(&home),
    }
}

/// A conversation id somewhere in one line of an agent's JSON output.
fn session_id_in_line(provider: &str, line: &str) -> Option<String> {
    let v: Value = serde_json::from_str(line.trim()).ok()?;
    fn walk(v: &Value, keys: &[&str]) -> Option<String> {
        match v {
            Value::Object(map) => {
                for k in keys {
                    if let Some(s) = map.get(*k).and_then(Value::as_str).filter(|s| s.len() >= 8) {
                        return Some(s.to_string());
                    }
                }
                map.values().find_map(|x| walk(x, keys))
            }
            Value::Array(a) => a.iter().find_map(|x| walk(x, keys)),
            _ => None,
        }
    }
    match provider {
        "codex" => (v.s("type") == "thread.started").then(|| v.opt_s("thread_id").map(|t| format!("codex-{t}"))).flatten(),
        "antigravity" => walk(&v, &["conversationId", "conversation_id", "cascadeId", "cascade_id"]).map(|t| format!("agy-{t}")),
        _ => walk(&v, &["session_id", "sessionId"]),
    }
}

fn start_member(shared: &Shared, team_id: &str, member: &Value, prompt: &str, shared_dir: &Path, spawner: &Spawner) {
    let member_id = member.s("id").to_string();
    let provider = member.s("provider").to_string();
    let cwd = member.s("cwd").to_string();
    let open = lock(shared).state.arr("teams").iter().find(|t| t.s("id") == team_id).map(|t| t.t("openApps")).unwrap_or(false);

    if let Spawner::Fake(prefix) = spawner {
        let sid = match provider.as_str() {
            "codex" => format!("codex-{prefix}-{member_id}"),
            "antigravity" => format!("agy-{prefix}-{member_id}"),
            _ => format!("{prefix}-{member_id}"),
        };
        register_member_session(shared, team_id, &member_id, &sid, false);
        let mut store = lock(shared);
        if let Some(i) = team_idx(&store.state, team_id) {
            store.state.arr_mut("teams")[i].arr_mut("fakePrompts").push(json!({ "to": sid, "text": prompt }));
        }
        return;
    }

    // Antigravity's command line keeps conversations of its own that its app never shows, so a
    // member there starts inside the app; the command line is only for Macs without the app.
    if provider == "antigravity" && crate::session_sync::antigravity_app_installed() {
        let (shared, team_id, member, prompt) = (shared.clone(), team_id.to_string(), member.clone(), format!("{prompt}\n\n{}", crate::agent_launch::scope_rule()));
        let shared_dir = shared_dir.to_path_buf();
        std::thread::spawn(move || {
            let dir = shared_dir.to_string_lossy().into_owned();
            match crate::session_sync::start_antigravity_conversation(&member, &[member.s("cwd"), &dir], &prompt) {
                Ok(sid) => {
                    set_member(&mut lock(&shared), &team_id, member.s("id"), |m| {
                        m.set("viaApp", true);
                        m.set("startedMs", crate::util::now_ms());
                    });
                    register_member_session(&shared, &team_id, member.s("id"), &sid, false);
                }
                Err(e) => {
                    let mut store = lock(&shared);
                    set_member(&mut store, &team_id, member.s("id"), |m| {
                        m.set("status", "failed");
                        m.set("error", e);
                    });
                    store.broadcast_state();
                }
            }
        });
        return;
    }

    let Some(bin) = find_bin(&provider) else {
        let mut store = lock(shared);
        set_member(&mut store, team_id, &member_id, |m| {
            m.set("status", "failed");
            m.set("error", crate::trf!("这台电脑上没找到 {} 的命令行", "No {} command line on this Mac", label(&provider)));
        });
        store.broadcast_state();
        return;
    };
    let shared_arg = shared_dir.to_string_lossy().into_owned();
    let claude_id = uuid_v4();
    let given = crate::team_rules::cli_options(&provider, member, &shared_arg);
    let strings = |items: &[&str]| items.iter().map(|s| s.to_string()).collect::<Vec<String>>();
    let args: Vec<String> = match provider.as_str() {
        "codex" => [
            strings(&["exec", "--json", "--skip-git-repo-check", "-c", crate::session_sync::CODEX_EDGEDOCK_TOOLS_OK]),
            crate::agent_launch::codex_args(),
            given,
            strings(&["-C", &cwd, "--", prompt]),
        ]
        .concat(),
        "antigravity" => vec![
            "--add-dir".into(), shared_arg, "--output-format".into(), "stream-json".into(), "-p".into(),
            format!("{prompt}\n\n{}", crate::agent_launch::scope_rule()),
        ],
        _ => {
            let title = lock(shared).state.arr("teams").iter().find(|t| t.s("id") == team_id).map(|t| take_chars(t.s("title"), 30).to_string());
            let name = format!("{} · {member_id}", title.unwrap_or_default());
            [strings(&["--session-id", &claude_id, "--name", &name]), given, crate::agent_launch::claude_args(&cwd, ""), strings(&["-p", prompt])].concat()
        }
    };
    if provider == "claude" {
        // Known before it starts, so even its first request is recognised as a member's.
        set_member(&mut lock(shared), team_id, &member_id, |m| m.set("sessionId", claude_id.clone()));
    }
    let (shared, team_id) = (shared.clone(), team_id.to_string());
    std::thread::spawn(move || {
        let mut cmd = crate::agent_launch::command(&bin);
        cmd.args(&args).current_dir(&cwd).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                let mut store = lock(&shared);
                set_member(&mut store, &team_id, &member_id, |m| {
                    m.set("status", "failed");
                    m.set("error", e.to_string());
                });
                store.broadcast_state();
                return;
            }
        };
        let mut known = if provider == "claude" { Some(claude_id.clone()) } else { None };
        if let Some(sid) = &known {
            // Claude writes the session file as it starts; give it a moment before opening.
            let (s, t, m, sid) = (shared.clone(), team_id.clone(), member_id.clone(), sid.clone());
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_secs(4));
                register_member_session(&s, &t, &m, &sid, open);
            });
        }
        let mut stderr_text = String::new();
        let err_pipe = child.stderr.take();
        let err_reader = std::thread::spawn(move || {
            let mut s = String::new();
            if let Some(mut p) = err_pipe {
                let _ = p.read_to_string(&mut s);
            }
            s
        });
        if let Some(out) = child.stdout.take() {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                if known.is_none() {
                    if let Some(sid) = session_id_in_line(&provider, &line) {
                        register_member_session(&shared, &team_id, &member_id, &sid, open);
                        known = Some(sid);
                    }
                }
            }
        }
        let ok = child.wait().map(|s| s.success()).unwrap_or(false);
        if let Ok(s) = err_reader.join() {
            stderr_text = s;
        }
        let mut store = lock(&shared);
        set_member(&mut store, &team_id, &member_id, |m| {
            if ok {
                m.set("status", "idle");
            } else {
                m.set("status", "failed");
                m.set("error", take_chars(stderr_text.trim(), 300).to_string());
            }
        });
        let line = if ok {
            crate::trf!("{member_id} 第一轮已完成", "{member_id} finished its first turn")
        } else {
            crate::trf!("{member_id} 启动失败", "{member_id} failed to start")
        };
        log(&mut store, &team_id, line);
        store.broadcast_state();
    });
}

fn uuid_v4() -> String {
    let mut b = [0u8; 16];
    if let Ok(mut f) = fs::File::open("/dev/urandom") {
        let _ = f.read_exact(&mut b);
    }
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32])
}

/// Hands one message to a session the way the rail's chat does (into its window when it is
/// open, else through its command line), in the background.
pub(crate) fn deliver(shared: &Shared, session_id: &str, text: &str, spawner: &Spawner) {
    let track_id = {
        let store = lock(shared);
        store
            .state
            .arr("tracks")
            .iter()
            .filter(|t| t.s("sessionId") == session_id)
            .max_by(|a, b| a.s("updatedAt").cmp(b.s("updatedAt")))
            .map(|t| t.s("id").to_string())
    };
    if let Spawner::Fake(_) = spawner {
        let mut store = lock(shared);
        let entry = json!({ "to": session_id, "text": text, "trackId": track_id });
        store.state.obj_mut("teamTestOutbox").entry("sent").or_insert_with(|| json!([]));
        if let Some(a) = store.state.obj_mut("teamTestOutbox").get_mut("sent").and_then(Value::as_array_mut) {
            a.push(entry);
        }
        return;
    }
    let Some(track_id) = track_id else { return };
    let (shared, text) = (shared.clone(), text.to_string());
    std::thread::spawn(move || {
        let _ = crate::orchestrator::chat_with_master(&shared, &json!({ "trackId": track_id, "message": text }));
    });
}

/// `POST /api/teams/send`: `{ teamId, from, to, content }`. `from`/`to`: "lead", a member id,
/// a provider name, or (to) "all".
pub fn send_team_message(shared: &Shared, body: &Value) -> Result<Value, String> {
    send_team_message_with(shared, body, &Spawner::Real)
}

pub fn send_team_message_with(shared: &Shared, body: &Value, spawner: &Spawner) -> Result<Value, String> {
    let content = body.s("content").trim().to_string();
    if content.is_empty() {
        return Err(crate::util::tr("content 不能为空", "content can't be empty").to_string());
    }
    let (team, targets, from) = {
        let store = lock(shared);
        let team_id = body.s("teamId");
        let team = team_idx(&store.state, team_id)
            .map(|i| store.state.arr("teams")[i].clone())
            .ok_or_else(|| crate::trf!("找不到协作组 {team_id}", "No team {team_id}"))?;
        let resolve = |who: &str| -> Option<(String, Option<String>)> {
            if who == "lead" {
                return Some(("lead".into(), team.at("lead").opt_s("sessionId").map(str::to_string)));
            }
            let p = normalize_provider(who);
            team.arr("members")
                .iter()
                .find(|m| m.s("id") == who || (p.is_some() && m.s("provider") == p.unwrap_or("")))
                .map(|m| (m.s("id").to_string(), m.opt_s("sessionId").map(str::to_string)))
                .or_else(|| {
                    (team.at("lead").s("provider") == p.unwrap_or("-"))
                        .then(|| ("lead".to_string(), team.at("lead").opt_s("sessionId").map(str::to_string)))
                })
        };
        let from = resolve(body.s("from")).map(|(id, _)| id).unwrap_or_else(|| body.s("from").to_string());
        let to = body.opt_s("to").unwrap_or("all");
        let targets: Vec<(String, Option<String>)> = if to == "all" {
            std::iter::once(("lead".to_string(), team.at("lead").opt_s("sessionId").map(str::to_string)))
                .chain(team.arr("members").iter().map(|m| (m.s("id").to_string(), m.opt_s("sessionId").map(str::to_string))))
                .filter(|(id, _)| *id != from)
                .collect()
        } else {
            vec![resolve(to).ok_or_else(|| crate::trf!("协作组里没有 {to}", "No {to} on this team"))?]
        };
        (team, targets, from)
    };
    let from_label = if from == "lead" {
        crate::trf!("组长（{}）", "the lead ({})", label(team.at("lead").s("provider")))
    } else {
        from.clone()
    };
    let to_names: Vec<&str> = targets.iter().map(|(id, _)| id.as_str()).collect();
    append(
        &Path::new(team.s("sharedDir")).join("messages.md"),
        &format!("\n## {} · {} → {}\n\n{}\n", now_iso(), from, to_names.join(", "), content),
    );
    let text = crate::trf!(
        "[EdgeDock 协作组「{}」· 来自 {}]\n{}\n\n（回复请用 edgedock_team send，teamId \"{}\"）",
        "[EdgeDock team \"{}\" · from {}]\n{}\n\n(Reply with edgedock_team send, teamId \"{}\")",
        team.s("title"),
        from_label,
        content,
        team.s("id")
    );
    let mut delivered = Vec::new();
    let mut waiting = Vec::new();
    for (id, sid) in &targets {
        match sid {
            Some(sid) => {
                deliver(shared, sid, &text, spawner);
                delivered.push(id.clone());
            }
            None => waiting.push(id.clone()),
        }
    }
    let mut store = lock(shared);
    if let Some(i) = team_idx(&store.state, team.s("id")) {
        let inbox = store.state.arr_mut("teams")[i].arr_mut("inbox");
        inbox.extend(targets.iter().map(|(id, _)| json!({ "to": id, "from": from, "content": content })));
        let extra = inbox.len().saturating_sub(60);
        inbox.drain(0..extra);
    }
    log(&mut store, team.s("id"), format!("{from} → {}: {}", to_names.join(", "), take_chars(&content, 80)));
    let from_sid = if from == "lead" {
        team.at("lead").s("sessionId").to_string()
    } else {
        team.arr("members").iter().find(|m| m.s("id") == from).map(|m| m.s("sessionId").to_string()).unwrap_or_default()
    };
    if !from_sid.is_empty() {
        let sids: Vec<&String> = targets.iter().filter_map(|(_, sid)| sid.as_ref()).collect();
        let to = if sids.len() == 1 { sids[0].as_str() } else { "all" };
        if !sids.is_empty() {
            crate::crew::record_event(&mut store, &from_sid, to, "msg", &content);
        }
    }
    store.broadcast_state();
    Ok(json!({ "ok": true, "delivered": delivered, "notStartedYet": waiting }))
}

/// `POST /api/teams/invite` (the rail's "拉人协作"): `{ sessionId, providers, mode, note? }`.
/// Asks the lead session itself to start the team, since it knows the task: it writes each
/// member's brief and calls `edgedock_team start`.
pub fn invite(shared: &Shared, body: &Value) -> Result<Value, String> {
    invite_with(shared, body, &Spawner::Real)
}

pub fn invite_with(shared: &Shared, body: &Value, spawner: &Spawner) -> Result<Value, String> {
    let sid = body.opt_s("sessionId").ok_or_else(|| crate::util::tr("缺少 sessionId", "sessionId is required").to_string())?;
    let providers: Vec<&str> = body.arr("providers").iter().filter_map(|p| p.as_str().and_then(normalize_provider)).collect();
    if providers.is_empty() {
        return Err(crate::util::tr("至少选一个要拉进来的", "Pick at least one to bring in").to_string());
    }
    let mode = body.opt_s("mode").filter(|m| MODES.contains(m)).unwrap_or("split");
    let note = body.s("note").trim().to_string();
    // The board starts the team itself: the lead may be an older session without the team tool,
    // and a request relayed into a session reads as someone else's, so it may not act on it.
    let (title, background) = {
        let store = lock(shared);
        let track = store
            .state
            .arr("tracks")
            .iter()
            .rev()
            .find(|t| t.s("sessionId") == sid)
            .cloned()
            .ok_or_else(|| crate::util::tr("看板上找不到这个会话", "This session isn't on the board").to_string())?;
        let title = take_chars(track.s("title").trim(), 40).to_string();
        let title = if title.is_empty() { crate::util::tr("协作任务", "Team task").to_string() } else { title };
        let lead = label(provider_of(sid));
        let recent: Vec<String> = store
            .state
            .arr("masterMessages")
            .iter()
            .filter(|m| m.s("relatedTrackId") == track.s("id"))
            .filter(|m| matches!(m.s("role"), "user" | "master"))
            .filter(|m| {
                let c = m.s("content").trim_start();
                !c.is_empty() && !c.starts_with("[EdgeDock") && !c.starts_with("This session is being continued")
            })
            .rev()
            .take(6)
            .map(|m| {
                let who = if m.s("role") == "user" { crate::util::tr("用户", "User") } else { lead };
                let text: String = m.s("content").split_whitespace().collect::<Vec<_>>().join(" ");
                format!("- {who}：{}", take_chars(&text, 400))
            })
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        (title, recent)
    };
    let lead = label(provider_of(sid));
    let extra = if note.is_empty() { String::new() } else { crate::trf!("\n用户补充：{note}", "\nThe user adds: {note}") };
    let history = if background.is_empty() {
        String::new()
    } else {
        crate::trf!("\n\n这个会话最近的对话（帮你了解背景）：\n{}", "\n\nThe session's latest messages (for background):\n{}", background.join("\n"))
    };
    let first = if mode == "race" {
        crate::util::tr(
            "先读项目和公共文件夹的 brief.md，弄清任务后独立把整个任务做一遍。",
            "Read the project and brief.md in the shared folder, then do the whole task on your own.",
        )
    } else {
        crate::util::tr(
            "组长会把详细说明写进 brief.md 并给你发消息分配具体的部分。在那之前先熟悉项目，在你的 .md 里写下你打算做哪部分，send 给 lead 确认后再动手改代码。",
            "The lead will write the details into brief.md and message you with your part. Until then, get to know the project, write in your .md which part you plan to take, and send it to the lead to confirm before you change code.",
        )
    };
    let brief = crate::trf!(
        "用户在 {lead} 会话「{title}」里发起了协作，想让你一起做这个会话正在做的任务。{extra}{history}\n\n{first}",
        "The user started a team from the {lead} session \"{title}\" and wants you to help with the task it is working on.{extra}{history}\n\n{first}"
    );
    let mut start = json!({
        "title": title, "mode": mode, "leadSessionId": sid, "fromRail": true,
        "members": providers.iter().map(|p| json!({ "provider": p, "brief": brief })).collect::<Vec<_>>(),
    });
    for key in ["teamsRoot", "openApps"] {
        if !body.at(key).is_null() {
            start.set(key, body.at(key).clone());
        }
    }
    start_team_with(shared, &start, spawner)
}

/// `POST /api/teams/finish`: `{ teamId }`. Marks the team done; the copies stay for the user.
pub fn finish_team(shared: &Shared, body: &Value) -> Result<Value, String> {
    let mut store = lock(shared);
    let team_id = body.s("teamId").to_string();
    let i = team_idx(&store.state, &team_id).ok_or_else(|| crate::trf!("找不到协作组 {team_id}", "No team {team_id}"))?;
    store.state.arr_mut("teams")[i].set("status", "done");
    log(&mut store, &team_id, crate::util::tr("协作组已结束", "Team finished").to_string());
    store.broadcast_state();
    Ok(json!({ "ok": true }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;

    fn board(dir: &Path) -> Shared {
        Store::in_memory(json!({
            "agents": [{"id": "agent-auto-antigravity-agylead", "role": "master", "sessionId": "agy-lead-1"}],
            "tracks": [{"id": "track-lead", "sessionId": "agy-lead-1", "cwd": dir.to_string_lossy(), "updatedAt": "2026-12-18T00:00:00Z"}],
            "harnessSessions": [{"provider": "antigravity", "sessionId": "agy-lead-1", "cwd": dir.to_string_lossy(), "updatedAt": "2026-12-18T00:00:00Z"}],
            "masterMessages": [], "epics": [],
        }))
        .into_shared()
    }

    fn tmpdir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("edgedock-team-{name}-{}", uid("t")));
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn a_team_gives_each_member_its_own_session_copy_and_shared_folder() {
        let proj = tmpdir("proj");
        let root = tmpdir("root");
        assert!(Command::new("git").arg("-C").arg(&proj).args(["init", "-q"]).status().unwrap().success());
        fs::write(proj.join("a.txt"), "x").unwrap();
        let _ = Command::new("git").arg("-C").arg(&proj).args(["add", "."]).status();
        let _ = Command::new("git")
            .arg("-C")
            .arg(&proj)
            .args(["-c", "user.email=t@t", "-c", "user.name=t", "commit", "-qm", "init"])
            .status();
        let shared = board(&proj);
        let res = start_team_with(
            &shared,
            &json!({
                "title": "Build the importer", "mode": "race", "leadSessionId": "agy-lead-1",
                "teamsRoot": root.to_string_lossy(),
                "members": [{"provider": "codex", "brief": "Do it"}, {"provider": "claude", "brief": "Do it too"}],
            }),
            &Spawner::Fake("s"),
        )
        .unwrap();
        let team = res.at("team");
        assert_eq!(team.s("mode"), "race");
        assert_eq!(team.at("lead").s("provider"), "antigravity");
        assert!(team.t("isGit"));
        let members = team.arr("members");
        assert_eq!(members.len(), 2);
        for m in members {
            assert!(Path::new(m.s("cwd")).join("a.txt").is_file(), "each member has its own copy");
            assert!(m.s("branch").starts_with("edgedock/"));
            assert_ne!(m.s("cwd"), proj.to_string_lossy());
        }
        assert!(Path::new(team.s("sharedDir")).join("brief.md").is_file());

        let store = lock(&shared);
        // Each member's session is on the board with a bookmark of its own, in the team.
        for sid in ["codex-s-codex", "s-claude"] {
            let t = store.state.arr("tracks").iter().find(|t| t.s("sessionId") == sid).expect("member track");
            assert_eq!(t.s("teamId"), team.s("id"));
            assert!(store.state.arr("agents").iter().any(|a| a.s("sessionId") == sid && a.s("role") == "master"));
        }
        let t = &store.state.arr("teams")[0];
        let prompts = t.arr("fakePrompts");
        assert!(prompts[0].s("text").contains(t.s("sharedDir")));
        assert!(prompts[0].s("text").contains("edgedock_team"));
        assert!(prompts[0].s("text").contains("Do it"));
        // The lead hears who is on the team.
        let sent = store.state.at("teamTestOutbox").arr("sent");
        assert_eq!(sent[0].s("to"), "agy-lead-1");
        assert_eq!(sent[0].s("trackId"), "track-lead");
        drop(store);
        let _ = fs::remove_dir_all(&proj);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn messages_reach_the_named_sessions_and_the_shared_log() {
        let proj = tmpdir("plain");
        let root = tmpdir("root2");
        let shared = board(&proj);
        let res = start_team_with(
            &shared,
            &json!({
                "title": "Plain folder", "sourceClient": "antigravity", "cwd": proj.to_string_lossy(),
                "teamsRoot": root.to_string_lossy(),
                "members": [{"provider": "codex", "brief": "A"}, {"provider": "codex", "brief": "B"}],
            }),
            &Spawner::Fake("p"),
        )
        .unwrap();
        let team = res.at("team").clone();
        assert!(!team.t("isGit"));
        let ids: Vec<&str> = team.arr("members").iter().map(|m| m.s("id")).collect();
        assert_eq!(ids, ["codex", "codex-2"], "two of the same kind get names of their own");
        assert_eq!(team.arr("members")[0].s("cwd"), proj.to_string_lossy(), "no git: the same folder");

        let r = send_team_message_with(
            &shared,
            &json!({"teamId": team.s("id"), "from": "codex", "to": "all", "content": "API is in api.rs"}),
            &Spawner::Fake("p"),
        )
        .unwrap();
        assert_eq!(r.at("delivered"), &json!(["lead", "codex-2"]));
        let r = send_team_message_with(
            &shared,
            &json!({"teamId": team.s("id"), "from": "lead", "to": "codex-2", "content": "Looks good"}),
            &Spawner::Fake("p"),
        )
        .unwrap();
        assert_eq!(r.at("delivered"), &json!(["codex-2"]));
        let store = lock(&shared);
        let sent: Vec<(&str, &str)> =
            store.state.at("teamTestOutbox").arr("sent").iter().map(|m| (m.s("to"), m.s("text"))).collect();
        assert!(sent.iter().any(|(to, text)| *to == "agy-lead-1" && text.contains("API is in api.rs")));
        assert!(sent.iter().any(|(to, text)| *to == "codex-p-codex-2" && text.contains("Looks good")));
        let log = fs::read_to_string(Path::new(team.s("sharedDir")).join("messages.md")).unwrap();
        assert!(log.contains("codex → lead, codex-2") && log.contains("lead → codex-2"));
        drop(store);
        assert!(send_team_message_with(&shared, &json!({"teamId": team.s("id"), "from": "lead", "to": "nobody", "content": "x"}), &Spawner::Fake("p")).is_err());
        let _ = fs::remove_dir_all(&proj);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn the_rail_starts_the_team_and_tells_the_lead() {
        let proj = tmpdir("inv");
        let root = tmpdir("invroot");
        let shared = board(&proj);
        {
            let mut store = lock(&shared);
            store.state.arr_mut("tracks")[0].set("title", "Fix the login page");
            store.state.arr_mut("masterMessages").push(json!({"relatedTrackId": "track-lead", "role": "user", "content": "the login button is broken"}));
            store.state.arr_mut("masterMessages").push(json!({"relatedTrackId": "track-lead", "role": "user", "content": "[EdgeDock] old invite"}));
        }
        let out = invite_with(
            &shared,
            &json!({"sessionId": "agy-lead-1", "providers": ["codex", "claude"], "mode": "solo", "note": "focus on tests", "teamsRoot": root.to_string_lossy(), "openApps": false}),
            &Spawner::Fake("i"),
        )
        .unwrap();
        let team = out.at("team");
        assert_eq!(team.s("title"), "Fix the login page");
        assert_eq!(team.s("mode"), "solo");
        assert_eq!(team.at("lead").s("sessionId"), "agy-lead-1");
        assert_eq!(team.arr("members").len(), 2);
        let brief = team.arr("members")[0].s("brief");
        assert!(brief.contains("focus on tests") && brief.contains("the login button is broken") && !brief.contains("old invite"));
        let store = lock(&shared);
        let to_lead = store.state.at("teamTestOutbox").arr("sent").iter().find(|m| m.s("to") == "agy-lead-1").cloned().unwrap();
        assert!(to_lead.s("text").contains("/api/teams/send") && to_lead.s("text").contains(team.s("id")));
        drop(store);
        assert!(invite_with(&shared, &json!({"sessionId": "agy-lead-1", "providers": []}), &Spawner::Fake("i")).is_err());
        assert!(invite_with(&shared, &json!({"sessionId": "nope", "providers": ["codex"]}), &Spawner::Fake("i")).is_err());
        let _ = fs::remove_dir_all(&proj);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_member_gets_no_more_room_than_its_lead_and_the_lead_answers_ordinary_requests() {
        let proj = tmpdir("perm");
        let root = tmpdir("permroot");
        let shared = board(&proj);
        let start = |level: &str| {
            start_team_with(
                &shared,
                &json!({
                    "title": "Perm", "leadSessionId": "agy-lead-1", "teamsRoot": root.to_string_lossy(), "fakeLeadLevel": level,
                    "members": [
                        {"provider": "claude", "brief": "A", "permission": "auto", "effort": "high", "model": "opus"},
                        {"provider": "codex", "brief": "B"},
                    ],
                }),
                &Spawner::Fake(if level == "auto" { "a" } else { "b" }),
            )
            .unwrap()
            .at("team")
            .clone()
        };
        let low = start("ask");
        assert_eq!(low.arr("members")[0].s("permission"), "ask", "asked for auto, capped at the lead's");
        let team = start("auto");
        assert_eq!(team.arr("members")[1].s("permission"), "auto", "nothing said: the lead's own");
        let mut store = lock(&shared);
        let set = member_settings(&store.state, "a-claude").unwrap();
        assert_eq!((set.s("effort"), set.s("model"), set.s("permission")), ("high", "opus", "auto"));

        let ask = |store: &mut Store, sid: &str, cmd: &str| {
            crate::permissions::create(store, &json!({"client": "claude", "sessionId": sid, "toolName": "Bash", "toolInput": {"command": cmd}})).s("id").to_string()
        };
        let shown = |store: &Store| store.state.arr("agents").iter().find(|a| a.s("sessionId") == "a-claude").unwrap().at("pendingApproval").s("id").to_string();
        let ok = ask(&mut store, "a-claude", "npm test");
        assert!(held_for_lead(&store.state, &ok) && shown(&store).is_empty(), "with the lead, not the user");
        let bad = ask(&mut store, "a-claude", "git push");
        let other = ask(&mut store, "someone-else", "npm test");
        assert!(!held_for_lead(&store.state, &other), "not a member: the user's as before");
        drop(store);
        let answer = |id: &str, extra: Value| {
            let mut b = json!({"teamId": team.s("id"), "requestId": id, "behavior": "allow", "fakeLeadLevel": "auto"});
            for (k, v) in extra.as_object().unwrap() {
                b.set(k, v.clone());
            }
            approve(&shared, &b)
        };
        assert!(answer(&ok, json!({"sessionId": "a-claude"})).is_err(), "a member can't approve");
        assert!(answer(&ok, json!({"fakeLeadLevel": "ask"})).is_err(), "beyond what the lead may do itself");
        assert!(answer(&bad, json!({})).is_err(), "pushing is the user's");
        {
            let mut store = lock(&shared);
            assert!(!held_for_lead(&store.state, &bad));
            crate::permissions::tidy(&mut store);
            assert!(!shown(&store).is_empty(), "handed on to the user");
        }
        assert!(answer(&bad, json!({"behavior": "deny", "reason": "no"})).is_ok(), "no is always fine");
        assert!(answer(&ok, json!({"sessionId": "agy-lead-1"})).is_ok());
        let mut store = lock(&shared);
        assert_eq!(crate::permissions::status(&mut store, &ok).at("decision").s("behavior"), "allow");
        assert_eq!(crate::permissions::status(&mut store, &bad).at("decision").s("behavior"), "deny");
        drop(store);

        // Waiting: a message for the lead comes back once.
        send_team_message_with(&shared, &json!({"teamId": team.s("id"), "from": "codex", "to": "lead", "content": "done"}), &Spawner::Fake("a")).unwrap();
        let ask_news = || news(&shared, &json!({"teamId": team.s("id"), "sessionId": "agy-lead-1"})).unwrap();
        assert_eq!(ask_news().arr("messages")[0].s("content"), "done");
        assert!(ask_news().arr("messages").is_empty());
        assert!(news(&shared, &json!({"teamId": team.s("id"), "sessionId": "a-claude"})).unwrap().arr("requests").is_empty());
        let _ = fs::remove_dir_all(&proj);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn session_ids_are_read_from_each_agents_output() {
        assert_eq!(session_id_in_line("codex", r#"{"type":"thread.started","thread_id":"019a-77"}"#).as_deref(), Some("codex-019a-77"));
        assert_eq!(session_id_in_line("codex", r#"{"type":"turn.started"}"#), None);
        assert_eq!(
            session_id_in_line("antigravity", r#"{"type":"init","data":{"conversationId":"abcd-1234-ef"}}"#).as_deref(),
            Some("agy-abcd-1234-ef")
        );
        assert_eq!(session_id_in_line("claude", "not json"), None);
        let id = uuid_v4();
        assert_eq!(id.len(), 36);
        assert_eq!(&id[14..15], "4");
    }
}
