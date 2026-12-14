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
            step("协作规则", sync_rules(&home.join(".claude").join("CLAUDE.md"))),
        ]
    });
    tool("codex", "Codex", codex, &|| {
        vec![
            step("登记看板", register_codex(&home.join(".codex").join("config.toml"), &bin)),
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
fn write_atomic(path: &Path, text: &str) -> Result<(), String> {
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
        if header.is_match(line) {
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
