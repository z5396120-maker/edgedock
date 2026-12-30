//! Codex runs a hook only after you trust it in Codex (/hooks, or 设置 → Hooks). It records that
//! trust in its config.toml as `[hooks.state."<key>"] trusted_hash = "sha256:…"`.
//!
//! Like the other tools that plug into Codex (Vibe Island, cmux), EdgeDock trusts its own
//! permission hook when you connect it. Codex itself names the key and the hash (its app server's
//! `hooks/list`), so nothing here depends on how Codex computes them. Only EdgeDock's own hook is
//! ever trusted; every other hook still waits for your review in Codex.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::mpsc;
use std::time::Duration;

use serde_json::{json, Value};

use crate::util::V;

const TRUST_START: &str = "# >>> edgedock hook trust (managed by EdgeDock)";
const TRUST_END: &str = "# <<< edgedock hook trust";

pub fn codex_bin() -> Option<String> {
    crate::bus::find_executable(
        &["codex"],
        &[
            "/Applications/ChatGPT.app/Contents/Resources/codex-cli/CodexCLI.app/Contents/MacOS/codex",
            "/Applications/Codex.app/Contents/Resources/codex",
        ],
    )
}

pub fn codex_home(home: &Path) -> PathBuf {
    std::env::var("CODEX_HOME")
        .ok()
        .filter(|s| !s.is_empty() && home == crate::util::home_dir().as_path())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".codex"))
}

fn is_ours(hook: &Value) -> bool {
    let cmd = hook.s("command");
    hook.s("source") == "user" && (cmd.contains("edgedock") || cmd.contains(crate::connect::LEGACY)) && cmd.contains("permission-hook codex")
}

/// EdgeDock's hooks as Codex sees them (`key`, `currentHash`, `trustStatus`), from `codex
/// app-server`'s `hooks/list`.
fn our_hooks(codex: &str, codex_home: &Path) -> Result<Vec<Value>, String> {
    let mut child = crate::agent_launch::command(codex)
        .arg("app-server")
        .env("CODEX_HOME", codex_home)
        .current_dir(codex_home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("{}{e}", crate::util::tr("打不开 Codex：", "Couldn't open Codex: ")))?;
    let mut stdin = child.stdin.take().ok_or(crate::util::tr("打不开 Codex", "Couldn't open Codex"))?;
    let stdout = child.stdout.take().ok_or(crate::util::tr("打不开 Codex", "Couldn't open Codex"))?;
    let (tx, rx) = mpsc::channel::<Value>();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if let Ok(v) = serde_json::from_str::<Value>(&line) {
                if v.get("id").and_then(Value::as_i64) == Some(2) && tx.send(v).is_err() {
                    break;
                }
            }
        }
    });
    let home = codex_home.to_string_lossy();
    let msgs = [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"clientInfo":{"name":"edgedock","version":env!("CARGO_PKG_VERSION")}}}),
        json!({"jsonrpc":"2.0","method":"initialized"}),
        json!({"jsonrpc":"2.0","id":2,"method":"hooks/list","params":{"cwds":[home]}}),
    ];
    for m in msgs {
        let _ = writeln!(stdin, "{m}");
    }
    let _ = stdin.flush();
    let reply = rx.recv_timeout(Duration::from_secs(20));
    drop(stdin);
    let _ = child.kill();
    let _ = child.wait();
    let reply = reply.map_err(|_| crate::util::tr("Codex 没有回应（版本可能太旧）", "Codex didn't respond (it may be too old)").to_string())?;
    if reply.at("error").is_object() {
        return Err(format!("{}{}", crate::util::tr("Codex 不支持自动信任：", "Codex can't be trusted automatically: "), reply.at("error").s("message")));
    }
    Ok(reply
        .at("result")
        .arr("data")
        .iter()
        .flat_map(|d| d.arr("hooks").iter())
        .filter(|h| is_ours(h))
        .cloned()
        .collect())
}

/// Writes `trusted_hash` for each `(key, hash)`: into a table Codex already has for that key,
/// otherwise into EdgeDock's own block at the end of the file.
fn write_trust(path: &Path, trusts: &[(String, String)]) -> Result<(), String> {
    let raw = std::fs::read_to_string(path).map_err(|e| if crate::util::is_en() { format!("Couldn't read {}: {e}", path.display()) } else { format!("读不了 {}：{e}", path.display()) })?;
    let mut lines: Vec<String> = Vec::new();
    let mut inside = false;
    for line in raw.lines() {
        let t = line.trim();
        if t == TRUST_START || t.starts_with("# >>> vibeplan hook trust") {
            inside = true;
            continue;
        }
        if inside || t == TRUST_END || t == "# <<< vibeplan hook trust" {
            if t == TRUST_END || t == "# <<< vibeplan hook trust" {
                inside = false;
            }
            continue;
        }
        lines.push(line.to_string());
    }
    let mut block: Vec<String> = Vec::new();
    for (key, hash) in trusts {
        let quoted = serde_json::to_string(key).map_err(|e| e.to_string())?;
        let header = format!("[hooks.state.{quoted}]");
        let hash_line = format!("trusted_hash = {}", serde_json::to_string(hash).map_err(|e| e.to_string())?);
        if let Some(at) = lines.iter().position(|l| l.trim() == header) {
            // Codex's own table for this hook (trusted before, then changed): update it in place.
            let end = lines[at + 1..].iter().position(|l| l.trim_start().starts_with('[')).map_or(lines.len(), |i| at + 1 + i);
            match lines[at + 1..end].iter().position(|l| l.trim_start().starts_with("trusted_hash")) {
                Some(i) => lines[at + 1 + i] = hash_line,
                None => lines.insert(at + 1, hash_line),
            }
        } else if raw.contains(&format!("{quoted} =")) || raw.contains(&format!("{quoted}=")) {
            return Err(if crate::util::is_en() { format!("The hook trust entry in {} uses a different format; left it unchanged", path.display()) } else { format!("{} 里的钩子信任记录用了别的写法，没有改动它", path.display()) });
        } else {
            block.push(header);
            block.push(hash_line);
        }
    }
    while lines.last().is_some_and(|l| l.trim().is_empty()) {
        lines.pop();
    }
    let mut text = lines.join("\n");
    if !block.is_empty() {
        text.push_str(&format!("\n\n{TRUST_START}\n{}\n{TRUST_END}", block.join("\n")));
    }
    text.push('\n');
    crate::connect::write_atomic(path, &text)
}

/// Makes sure Codex trusts EdgeDock's permission hook. `Ok(false)` when there is none.
pub fn ensure_trusted(codex_home: &Path) -> Result<bool, String> {
    let codex = codex_bin().ok_or(crate::util::tr("没找到 Codex", "Codex not found"))?;
    let hooks = our_hooks(&codex, codex_home)?;
    if hooks.is_empty() {
        return Ok(false);
    }
    let todo: Vec<(String, String)> = hooks
        .iter()
        .filter(|h| h.s("trustStatus") != "trusted" && h.t("key") && h.t("currentHash"))
        .map(|h| (h.s("key").to_string(), h.s("currentHash").to_string()))
        .collect();
    if todo.is_empty() {
        return Ok(true);
    }
    write_trust(&codex_home.join("config.toml"), &todo)?;
    // Codex reads it back: only its own word counts.
    let after = our_hooks(&codex, codex_home)?;
    if after.iter().all(|h| h.s("trustStatus") == "trusted") {
        Ok(true)
    } else {
        Err(crate::util::tr("Codex 没认这条信任记录", "Codex didn't accept the trust entry").into())
    }
}

/// The board checks now and then (a Codex update can make it ask again) and fixes it quietly;
/// when it cannot, it tells you once where to click.
pub fn watch(shared: crate::store::Shared) {
    let mut told = false;
    std::thread::sleep(Duration::from_secs(20));
    loop {
        let home = codex_home(&crate::util::home_dir());
        let has_hook = std::fs::read_to_string(home.join("config.toml")).is_ok_and(|t| t.contains("permission-hook codex"));
        if has_hook && codex_bin().is_some() {
            match ensure_trusted(&home) {
                Ok(_) => told = false,
                Err(err) if !told => {
                    told = true;
                    let mut store = crate::http::lock(&shared);
                    store.push_notification(json!({
                        "kind": "needs_input",
                        "title": crate::util::tr("Codex 还没信任 EdgeDock 的批准钩子", "Codex doesn't trust EdgeDock's approval hook yet"),
                        "message": if crate::util::is_en() { format!("Trust it once in Codex under Settings → Hooks (or /hooks in the CLI) so the rail can approve Codex actions. ({err})") } else { format!("在 Codex 的「设置 → Hooks」（或命令行 /hooks）里点一次信任，侧栏才能批准 Codex 的操作。（{err}）") },
                    }));
                    store.broadcast_state();
                }
                Err(_) => {}
            }
        }
        std::thread::sleep(Duration::from_secs(30 * 60));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trust_goes_into_codex_table_or_our_block() {
        let dir = std::env::temp_dir().join(format!("vp-trust-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let cfg = dir.join("config.toml");
        std::fs::write(&cfg, "model = \"x\"\n\n[hooks.state.\"/h/config.toml:stop:0:0\"]\ntrusted_hash = \"sha256:old\"\n\n[other]\na = 1\n").unwrap();
        let t = vec![
            ("/h/config.toml:stop:0:0".to_string(), "sha256:new".to_string()),
            ("/h/config.toml:permission_request:0:0".to_string(), "sha256:p1".to_string()),
        ];
        write_trust(&cfg, &t).unwrap();
        write_trust(&cfg, &t[1..]).unwrap();
        let text = std::fs::read_to_string(&cfg).unwrap();
        assert!(text.contains("[hooks.state.\"/h/config.toml:stop:0:0\"]\ntrusted_hash = \"sha256:new\""), "{text}");
        assert_eq!(text.matches(TRUST_START).count(), 1);
        assert_eq!(text.matches("permission_request:0:0").count(), 1);
        assert!(text.contains("[other]\na = 1"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
