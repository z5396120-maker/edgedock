//! `vibeplan connect` — hooks the board into the AI coding tools on this Mac, so a downloaded
//! app needs no Node, no `claude` CLI and no terminal:
//!
//! * Claude Code: the `vibeplan` MCP server in `~/.claude.json` (user scope), the status line
//!   that reports Claude's official 5h / 7d quota (only when there is none yet), and the rules.
//! * Codex: `[mcp_servers.vibeplan]` in `~/.codex/config.toml`, and the rules in `AGENTS.md`.
//! * Antigravity / Gemini: `mcpServers.vibeplan` in `~/.gemini/config/mcp_config.json`, and
//!   the rules in `GEMINI.md`.
//!
//! Tools that are not installed are skipped. Each file is copied to `<file>.vibeplan.bak` the
//! first time it is changed, settings already there are kept, and running it again changes
//! nothing more. `--check` only reports what is installed; `--json` prints the result as JSON.

use serde_json::{json, Map, Value};
use std::fs;
use std::path::{Path, PathBuf};

use crate::util::home_dir;

const RULES: &str = include_str!("../../docs/VIBEPLAN_AGENT_RULES.md");
const RULES_START: &str = "<!-- vibeplan-mcp-rules:start -->";
const RULES_END: &str = "<!-- vibeplan-mcp-rules:end -->";

pub fn run(args: &[String]) -> i32 {
    let check = args.iter().any(|a| a == "--check");
    let as_json = args.iter().any(|a| a == "--json");
    let report = connect(&home_dir(), check);
    if as_json {
        println!("{}", report);
    } else {
        if let Some(w) = report.get("error").and_then(Value::as_str) {
            println!("[STOP] {w}");
        }
        for tool in report["tools"].as_array().into_iter().flatten() {
            let name = tool["name"].as_str().unwrap_or("");
            if !tool["installed"].as_bool().unwrap_or(false) {
                println!("[SKIP] {name}: 未安装");
                continue;
            }
            for step in tool["steps"].as_array().into_iter().flatten() {
                let tag = if step["ok"].as_bool().unwrap_or(false) { "OK" } else { "FAIL" };
                println!("[{tag}] {name} · {}: {}", step["what"].as_str().unwrap_or(""), step["detail"].as_str().unwrap_or(""));
            }
        }
    }
    if report.get("error").is_some() { 1 } else { 0 }
}

/// Where the MCP clients should start `vibeplan` from, or why that place will not last.
fn server_bin() -> Result<String, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let exe = exe.canonicalize().unwrap_or(exe);
    let path = exe.to_string_lossy().to_string();
    // Opened straight from the disk image or the Downloads quarantine copy: that path is gone
    // after a restart, and every tool would point at nothing.
    if path.starts_with("/Volumes/") || path.contains("/AppTranslocation/") {
        return Err("请先把 VibePlan Studio 拖进「应用程序」文件夹，从那里打开后再接入。".to_string());
    }
    Ok(path)
}

fn connect(home: &Path, check: bool) -> Value {
    let claude = home.join(".claude").is_dir() || home.join(".claude.json").is_file();
    let codex = home.join(".codex").is_dir()
        || Path::new("/Applications/Codex.app").exists()
        || Path::new("/Applications/ChatGPT.app/Contents/Resources/codex-cli").exists();
    // Antigravity keeps its MCP servers in ~/.gemini/config; Gemini CLI alone does not use it.
    let gemini = home.join(".gemini").join("config").is_dir() || Path::new("/Applications/Antigravity.app").exists();

    let mut out = Map::new();
    let bin = match server_bin() {
        Ok(bin) => bin,
        Err(err) if check => {
            out.insert("warning".into(), json!(err));
            String::new()
        }
        Err(err) => {
            out.insert("error".into(), json!(err));
            out.insert("tools".into(), json!(tools_only(claude, codex, gemini)));
            return Value::Object(out);
        }
    };
    out.insert("bin".into(), json!(bin));

    let mut tools = Vec::new();
    let mut tool = |id: &str, name: &str, installed: bool, steps: &dyn Fn() -> Vec<Value>| {
        let steps = if installed && !check { steps() } else { Vec::new() };
        tools.push(json!({ "id": id, "name": name, "installed": installed, "steps": steps }));
    };
    tool("claude", "Claude Code", claude, &|| {
        vec![
            step("登记看板", register_claude(&home.join(".claude.json"), &bin)),
            step("额度读数", claude_status_line(&home.join(".claude").join("settings.json"), &bin)),
            step("在看板上批准操作", claude_permission_hook(&home.join(".claude").join("settings.json"), &bin)),
            step("协作规则", sync_rules(&home.join(".claude").join("CLAUDE.md"))),
        ]
    });
    tool("codex", "Codex", codex, &|| {
        vec![
            step("登记看板", register_codex(&home.join(".codex").join("config.toml"), &bin)),
            step("在看板上批准操作", codex_permission_hook(&home.join(".codex").join("config.toml"), &bin)),
            step("信任批准钩子", trust_codex_hook(home)),
            step("协作规则", sync_rules(&home.join(".codex").join("AGENTS.md"))),
        ]
    });
    tool("antigravity", "Antigravity / Gemini", gemini, &|| {
        vec![
            step("登记看板", register_gemini(&home.join(".gemini").join("config").join("mcp_config.json"), &bin)),
            step("协作规则", sync_rules(&home.join(".gemini").join("GEMINI.md"))),
        ]
    });
    out.insert("tools".into(), json!(tools));
    Value::Object(out)
}

fn tools_only(claude: bool, codex: bool, gemini: bool) -> Vec<Value> {
    [("claude", "Claude Code", claude), ("codex", "Codex", codex), ("antigravity", "Antigravity / Gemini", gemini)]
        .iter()
        .map(|(id, name, installed)| json!({ "id": id, "name": name, "installed": installed, "steps": [] }))
        .collect()
}

fn step(what: &str, result: Result<String, String>) -> Value {
    match result {
        Ok(detail) => json!({ "what": what, "ok": true, "detail": detail }),
        Err(detail) => json!({ "what": what, "ok": false, "detail": detail }),
    }
}

/// Keeps the file as it was before VibePlan first touched it.
fn backup_once(path: &Path) -> Result<(), String> {
    if !path.is_file() {
        return Ok(());
    }
    let bak = PathBuf::from(format!("{}.vibeplan.bak", path.display()));
    if !bak.exists() {
        fs::copy(path, &bak).map_err(|e| format!("备份 {} 失败：{e}", path.display()))?;
    }
    Ok(())
}

/// Writes through a temporary file so a crash never leaves half a config behind. A symlink is
/// followed (the user's dotfiles stay linked) and the file keeps its permissions.
pub(crate) fn write_atomic(path: &Path, text: &str) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let real = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let path = real.as_path();
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(|e| format!("建不了 {}：{e}", dir.display()))?;
    }
    if fs::read_to_string(path).ok().as_deref() == Some(text) {
        return Ok(());
    }
    backup_once(path)?;
    let tmp = PathBuf::from(format!("{}.vibeplan-tmp{}", path.display(), std::process::id()));
    fs::write(&tmp, text).map_err(|e| format!("写不了 {}：{e}", path.display()))?;
    // Same permissions as before; a new settings file is private to the user.
    let mode = fs::metadata(path).map(|m| m.permissions().mode() & 0o7777).unwrap_or(0o600);
    let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(mode));
    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("写不了 {}：{e}", path.display())
    })
}

/// Reads a JSON object; a missing or empty file is an empty object, anything else that is not
/// an object is left alone.
fn read_json_object(path: &Path) -> Result<Map<String, Value>, String> {
    let raw = match fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Map::new()),
        Err(err) => return Err(format!("读不了 {}：{err}", path.display())),
    };
    if raw.trim().is_empty() {
        return Ok(Map::new());
    }
    match serde_json::from_str::<Value>(&raw) {
        Ok(Value::Object(map)) => Ok(map),
        _ => Err(format!("{} 不是有效的设置文件，没有改动它", path.display())),
    }
}

fn write_json(path: &Path, map: Map<String, Value>) -> Result<(), String> {
    let text = serde_json::to_string_pretty(&Value::Object(map)).map_err(|e| e.to_string())? + "\n";
    write_atomic(path, &text)
}

fn mcp_entry(bin: &str) -> Value {
    json!({ "command": bin, "args": ["mcp"] })
}

/// Adds `vibeplan` to the user-scope MCP servers, keeping every other server.
fn set_mcp_server(path: &Path, entry: Value) -> Result<String, String> {
    let mut map = read_json_object(path)?;
    let servers = map.entry("mcpServers").or_insert_with(|| json!({}));
    let Some(servers) = servers.as_object_mut() else {
        return Err(format!("{} 里的 mcpServers 格式不对，没有改动它", path.display()));
    };
    let already = servers.get("vibeplan") == Some(&entry);
    servers.insert("vibeplan".into(), entry);
    write_json(path, map)?;
    Ok(if already { "已接入".into() } else { "已接入看板".into() })
}

fn register_claude(path: &Path, bin: &str) -> Result<String, String> {
    let mut entry = mcp_entry(bin);
    entry["type"] = json!("stdio");
    entry["env"] = json!({});
    let done = set_mcp_server(path, entry)?;
    // Claude Code rewrites this file from memory while it runs; check the entry stayed.
    if cfg!(not(test)) {
        std::thread::sleep(std::time::Duration::from_millis(1500));
    }
    let kept = read_json_object(path)
        .ok()
        .and_then(|m| m.get("mcpServers").and_then(|s| s.get("vibeplan")).cloned())
        .is_some();
    if kept {
        Ok(done)
    } else {
        Err("Claude Code 正在运行，把设置改回去了。请先完全退出 Claude Code，再点一次接入。".into())
    }
}

fn register_gemini(path: &Path, bin: &str) -> Result<String, String> {
    set_mcp_server(path, mcp_entry(bin))
}

/// Claude's official quota only reaches the board through a status line; one the user set up
/// is never replaced.
fn claude_status_line(path: &Path, bin: &str) -> Result<String, String> {
    let mut map = read_json_object(path)?;
    if let Some(current) = map.get("statusLine") {
        let cmd = current.get("command").and_then(Value::as_str).unwrap_or("");
        if !cmd.contains("vibeplan") {
            return Ok("你已有自己的状态栏，保留不动；Claude 额度只显示用量".into());
        }
    }
    map.insert(
        "statusLine".into(),
        json!({ "type": "command", "command": format!("\"{bin}\" statusline"), "refreshInterval": 60 }),
    );
    write_json(path, map)?;
    Ok("已开启官方额度读数".into())
}

/// Claude Code asks the board before showing its own permission prompt (PermissionRequest hook);
/// with no board running the hook steps aside at once. Other hooks of the user are kept.
fn claude_permission_hook(path: &Path, bin: &str) -> Result<String, String> {
    let mut map = read_json_object(path)?;
    let command = format!("\"{bin}\" permission-hook claude");
    let hooks = map.entry("hooks").or_insert_with(|| json!({}));
    let Some(hooks) = hooks.as_object_mut() else {
        return Err(format!("{} 里的 hooks 不是常见写法，没有改动它", path.display()));
    };
    let list = hooks.entry("PermissionRequest").or_insert_with(|| json!([]));
    let Some(list) = list.as_array_mut() else {
        return Err(format!("{} 里的 PermissionRequest 不是常见写法，没有改动它", path.display()));
    };
    // Drop an older copy of ours (any install path), keep everything else.
    let is_ours = |h: &Value| h.get("command").and_then(Value::as_str).is_some_and(|c| c.contains("permission-hook claude") && c.contains("vibeplan"));
    for group in list.iter_mut() {
        if let Some(inner) = group.get_mut("hooks").and_then(Value::as_array_mut) {
            inner.retain(|h| !is_ours(h));
        }
    }
    list.retain(|g| g.get("hooks").and_then(Value::as_array).is_none_or(|a| !a.is_empty()));
    list.push(json!({ "hooks": [{ "type": "command", "command": command, "timeout": 600 }] }));
    write_json(path, map)?;
    Ok("已开启：Claude 要你批准的操作，侧栏上也能点允许 / 拒绝".into())
}

/// Codex skips a hook until it is trusted; VibePlan trusts its own one, as Codex's /hooks would.
fn trust_codex_hook(home: &Path) -> Result<String, String> {
    match crate::codex_trust::ensure_trusted(&crate::codex_trust::codex_home(home)) {
        Ok(true) => Ok("Codex 已信任 VibePlan 的批准钩子，不用再去 Codex 里点".into()),
        Ok(false) => Ok("Codex 里没找到这个钩子，跳过".into()),
        Err(err) => Err(format!("{err}；请在 Codex 的「设置 → Hooks」（或命令行 /hooks）里点一次信任")),
    }
}

const CODEX_HOOK_START: &str = "# >>> vibeplan permission hook (managed by VibePlan Studio)";
const CODEX_HOOK_END: &str = "# <<< vibeplan permission hook";

/// Codex runs its PermissionRequest hooks only after you trust them once in Codex itself.
fn codex_permission_hook(path: &Path, bin: &str) -> Result<String, String> {
    let raw = match fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(err) => return Err(format!("读不了 {}：{err}", path.display())),
    };
    // Take out older copies of our hook (with or without the marker lines around them).
    let lines: Vec<&str> = raw.lines().collect();
    let is_header = |l: &str| l.trim_start().starts_with('[');
    let mut kept: Vec<&str> = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let t = lines[i].trim();
        if t == CODEX_HOOK_START || t == CODEX_HOOK_END {
            i += 1;
            continue;
        }
        if t == "[[hooks.PermissionRequest]]" {
            let mut j = i + 1;
            while j < lines.len() && lines[j].trim().is_empty() {
                j += 1;
            }
            if j < lines.len() && lines[j].trim() == "[[hooks.PermissionRequest.hooks]]" {
                let mut k = j + 1;
                let is_marker = |l: &str| l.trim_start().starts_with("# >>>") || l.trim_start().starts_with("# <<<");
                while k < lines.len() && !is_header(lines[k]) && !is_marker(lines[k]) {
                    k += 1;
                }
                let body = lines[j + 1..k].join("\n");
                if body.contains("permission-hook codex") && body.contains("vibeplan") {
                    i = k;
                    continue;
                }
            }
        }
        kept.push(lines[i]);
        i += 1;
    }
    let mut rest = kept.join("\n");
    while rest.contains("\n\n\n") {
        rest = rest.replace("\n\n\n", "\n\n");
    }
    // Hooks written another way (inline tables) cannot take an appended table safely.
    let inline = regex::Regex::new(r#"(?m)^\s*(hooks\s*=|hooks\s*\.\s*PermissionRequest\s*=|PermissionRequest\s*=)"#).unwrap();
    if inline.is_match(&rest) {
        return Err(format!("{} 里的 hooks 用了别的写法，没有改动它", path.display()));
    }
    let mut text = rest.trim_end().to_string();
    if !text.is_empty() {
        text.push_str("\n\n");
    }
    let command = format!("\"{bin}\" permission-hook codex");
    if command.contains('\'') {
        return Err("安装路径里有单引号，没法写进 Codex 设置".into());
    }
    text.push_str(&format!(
        "{CODEX_HOOK_START}\n[[hooks.PermissionRequest]]\n[[hooks.PermissionRequest.hooks]]\ntype = \"command\"\ncommand = '{command}'\ntimeout = 600\n{CODEX_HOOK_END}\n"
    ));
    write_atomic(path, &text)?;
    Ok("已开启：Codex 要你批准的操作，侧栏上也能点允许 / 拒绝".into())
}

/// Replaces any `[mcp_servers.vibeplan]` table (and its sub-tables) at the end of the file.
fn register_codex(path: &Path, bin: &str) -> Result<String, String> {
    let raw = match fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(err) => return Err(format!("读不了 {}：{err}", path.display())),
    };
    let ours = regex::Regex::new(r#"^\s*\[\s*mcp_servers\s*\.\s*"?vibeplan"?\s*(\]|\.)"#).unwrap();
    let header = regex::Regex::new(r#"^\s*\[\[?\s*[A-Za-z0-9_"'.\- ]+\]\]?\s*(#.*)?$"#).unwrap();
    let inline = regex::Regex::new(r#"^\s*(mcp_servers\s*\.\s*)?"?vibeplan"?\s*(\.|=)"#).unwrap();
    let mut out: Vec<&str> = Vec::new();
    let mut skipping = false;
    let mut table = String::new();
    for line in raw.lines() {
        let t = line.trim();
        if ours.is_match(line) {
            skipping = true;
            continue;
        }
        if header.is_match(line) || t.starts_with("# >>> vibeplan") {
            skipping = false;
            table = t.to_string();
        } else if !skipping && inline.is_match(line)
            && (table.is_empty() || table.trim_matches(|c| c == '[' || c == ']').trim() == "mcp_servers")
        {
            // `vibeplan = { ... }` or `mcp_servers.vibeplan.command = ...`: editing that by line
            // could break the file, so leave it to the user.
            return Err(format!("{} 里已用别的写法配置了 vibeplan，没有改动它", path.display()));
        }
        if !skipping {
            out.push(line);
        }
    }
    while out.last().is_some_and(|l| l.trim().is_empty()) {
        out.pop();
    }
    let mut text = out.join("\n");
    if !text.is_empty() {
        text.push_str("\n\n");
    }
    let quoted = serde_json::to_string(bin).map_err(|e| e.to_string())?;
    text.push_str(&format!("[mcp_servers.vibeplan]\ncommand = {quoted}\nargs = [\"mcp\"]\n"));
    write_atomic(path, &text)?;
    Ok("已接入看板".into())
}

/// Puts the rules block in the file, replacing an older copy between the markers.
fn sync_rules(path: &Path) -> Result<String, String> {
    let block = RULES.trim();
    let existing = match fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(err) => return Err(format!("读不了 {}：{err}", path.display())),
    };
    let next = match (existing.find(RULES_START), existing.find(RULES_END)) {
        (Some(s), Some(e)) if e > s => {
            let before = existing[..s].trim_end();
            let after = existing[e + RULES_END.len()..].trim_start();
            [before, block, after].iter().filter(|p| !p.is_empty()).cloned().collect::<Vec<_>>().join("\n\n") + "\n"
        }
        _ => {
            let trimmed = existing.trim();
            if trimmed.is_empty() { format!("{block}\n") } else { format!("{trimmed}\n\n{block}\n") }
        }
    };
    write_atomic(path, &next)?;
    Ok("已同步".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_home(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("vibeplan-connect-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn claude_keeps_other_servers_and_backs_up_once() {
        let home = tmp_home("claude");
        let cfg = home.join(".claude.json");
        fs::write(&cfg, r#"{"numStartups":3,"mcpServers":{"other":{"command":"x"}}}"#).unwrap();
        assert!(register_claude(&cfg, "/Applications/VibePlan Studio.app/Contents/MacOS/vibeplan").is_ok());
        assert!(register_claude(&cfg, "/Applications/VibePlan Studio.app/Contents/MacOS/vibeplan").is_ok());
        let v: Value = serde_json::from_str(&fs::read_to_string(&cfg).unwrap()).unwrap();
        assert_eq!(v["numStartups"], 3);
        assert_eq!(v["mcpServers"]["other"]["command"], "x");
        assert_eq!(v["mcpServers"]["vibeplan"]["args"], json!(["mcp"]));
        let bak = fs::read_to_string(home.join(".claude.json.vibeplan.bak")).unwrap();
        assert!(bak.contains("numStartups") && !bak.contains("vibeplan"));
        // Keys keep their order: the user's file is not reshuffled.
        let text = fs::read_to_string(&cfg).unwrap();
        assert!(text.find("numStartups").unwrap() < text.find("mcpServers").unwrap());
    }

    #[test]
    fn broken_json_is_left_alone() {
        let home = tmp_home("broken");
        let cfg = home.join(".claude.json");
        fs::write(&cfg, "{ not json").unwrap();
        assert!(register_claude(&cfg, "/x").is_err());
        assert_eq!(fs::read_to_string(&cfg).unwrap(), "{ not json");
    }

    #[test]
    fn status_line_of_the_user_is_kept() {
        let home = tmp_home("status");
        let cfg = home.join("settings.json");
        fs::write(&cfg, r#"{"statusLine":{"type":"command","command":"my-line"}}"#).unwrap();
        assert!(claude_status_line(&cfg, "/x").unwrap().contains("保留"));
        assert!(fs::read_to_string(&cfg).unwrap().contains("my-line"));
        let fresh = home.join("fresh.json");
        claude_status_line(&fresh, "/x").unwrap();
        assert!(fs::read_to_string(&fresh).unwrap().contains("statusline"));
    }

    #[test]
    fn codex_table_is_replaced_not_duplicated() {
        let home = tmp_home("codex");
        let cfg = home.join("config.toml");
        fs::write(&cfg, "model = \"gpt\"\n\n[mcp_servers.vibeplan]\ncommand = \"/old\"\nargs = [\"mcp\"]\n\n[profiles.a]\nx = 1\n").unwrap();
        register_codex(&cfg, "/new path/vibeplan").unwrap();
        register_codex(&cfg, "/new path/vibeplan").unwrap();
        let text = fs::read_to_string(&cfg).unwrap();
        assert_eq!(text.matches("[mcp_servers.vibeplan]").count(), 1);
        assert!(text.contains("command = \"/new path/vibeplan\""));
        assert!(text.contains("[profiles.a]") && text.contains("model = \"gpt\"") && !text.contains("/old"));
    }

    #[test]
    fn codex_inline_form_is_left_alone() {
        let home = tmp_home("codex-inline");
        let cfg = home.join("config.toml");
        let before = "[mcp_servers]\nvibeplan = { command = \"/x\" }\n";
        fs::write(&cfg, before).unwrap();
        assert!(register_codex(&cfg, "/y").is_err());
        assert_eq!(fs::read_to_string(&cfg).unwrap(), before);
        let quoted = home.join("q.toml");
        fs::write(&quoted, "[mcp_servers.\"vibeplan\"] # old\ncommand = \"/x\"\nenv = { A = \"1\" }\n\n[other]\nk = [\n  \"[x]\",\n]\n").unwrap();
        register_codex(&quoted, "/y").unwrap();
        let text = fs::read_to_string(&quoted).unwrap();
        assert!(!text.contains("/x") && text.contains("[other]") && text.contains("\"[x]\""));
    }

    #[test]
    fn symlink_and_permissions_are_kept() {
        use std::os::unix::fs::PermissionsExt;
        let home = tmp_home("link");
        let real = home.join("dotfiles-CLAUDE.md");
        fs::write(&real, "# mine\n").unwrap();
        fs::set_permissions(&real, fs::Permissions::from_mode(0o600)).unwrap();
        let link = home.join("CLAUDE.md");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        sync_rules(&link).unwrap();
        assert!(fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
        assert!(fs::read_to_string(&real).unwrap().contains(RULES_START));
        assert_eq!(fs::metadata(&real).unwrap().permissions().mode() & 0o777, 0o600);
    }

    #[test]
    fn permission_hooks_are_added_once_and_others_kept() {
        let home = tmp_home("perm-hook");
        let settings = home.join("settings.json");
        fs::write(&settings, r#"{"hooks":{"PermissionRequest":[{"matcher":"Bash","hooks":[{"type":"command","command":"/mine.sh"}]}],"Stop":[]}}"#).unwrap();
        claude_permission_hook(&settings, "/A/vibeplan").unwrap();
        claude_permission_hook(&settings, "/B/vibeplan").unwrap();
        let v: Value = serde_json::from_str(&fs::read_to_string(&settings).unwrap()).unwrap();
        let list = v["hooks"]["PermissionRequest"].as_array().unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0]["hooks"][0]["command"], "/mine.sh");
        assert_eq!(list[1]["hooks"][0]["command"], "\"/B/vibeplan\" permission-hook claude");
        assert!(v["hooks"]["Stop"].is_array());

        let cfg = home.join("config.toml");
        fs::write(&cfg, "model = \"x\"\n\n[[hooks.PreToolUse]]\nmatcher = \"^Bash$\"\n").unwrap();
        for bin in ["/A/vibeplan", "/B/vibeplan"] {
            register_codex(&cfg, bin).unwrap();
            codex_permission_hook(&cfg, bin).unwrap();
            register_codex(&cfg, bin).unwrap();
            codex_permission_hook(&cfg, bin).unwrap();
        }
        let text = fs::read_to_string(&cfg).unwrap();
        assert_eq!(text.matches("[[hooks.PermissionRequest]]").count(), 1, "{text}");
        assert_eq!(text.matches("[mcp_servers.vibeplan]").count(), 1, "{text}");
        assert_eq!(text.matches(CODEX_HOOK_START).count(), 1, "{text}");
        assert!(text.contains("'\"/B/vibeplan\" permission-hook codex'") && !text.contains("/A/"));
        assert!(text.contains("[[hooks.PreToolUse]]"));
        let inline = home.join("inline.toml");
        fs::write(&inline, "hooks = { }\n").unwrap();
        assert!(codex_permission_hook(&inline, "/B/vibeplan").is_err());
    }

    #[test]
    fn rules_are_replaced_between_markers() {
        let home = tmp_home("rules");
        let md = home.join("CLAUDE.md");
        fs::write(&md, format!("# mine\n\n{RULES_START}\nold\n{RULES_END}\n\ntail\n")).unwrap();
        sync_rules(&md).unwrap();
        sync_rules(&md).unwrap();
        let text = fs::read_to_string(&md).unwrap();
        assert!(text.starts_with("# mine") && text.trim_end().ends_with("tail"));
        assert_eq!(text.matches(RULES_START).count(), 1);
        assert!(!text.contains("\nold\n"));
    }

    #[test]
    fn missing_tools_are_skipped_and_nothing_is_written() {
        let home = tmp_home("empty");
        let report = connect(&home, false);
        if report.get("error").is_none() {
            for t in report["tools"].as_array().unwrap() {
                if t["id"] == "claude" {
                    assert_eq!(t["installed"], false);
                }
            }
            assert!(!home.join(".claude.json").exists());
        }
    }
}
