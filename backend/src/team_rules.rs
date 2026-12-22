//! How far a team member may go, and which of its requests the lead may answer.
//!
//! A member never gets more room than its lead has. What it asks for goes to the lead first when
//! it is ordinary work inside the member's own folders; anything else (deleting, publishing,
//! files elsewhere, the network, anything hard to read) goes to the user.

use crate::util::V;
use serde_json::{json, Value};
use std::path::{Component, Path, PathBuf};

/// `Ask`: everything that changes something is asked for. `Edits`: file edits go ahead.
/// `Auto`: work inside the project goes ahead, the rest is asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Ask,
    Edits,
    Auto,
}

impl Level {
    pub fn parse(s: &str) -> Level {
        match s {
            "auto" => Level::Auto,
            "edits" => Level::Edits,
            _ => Level::Ask,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Level::Ask => "ask",
            Level::Edits => "edits",
            Level::Auto => "auto",
        }
    }
}

/// The level a Claude permission mode stands for.
pub fn claude_level(mode: &str) -> Level {
    match mode {
        "auto" | "bypassPermissions" => Level::Auto,
        "acceptEdits" => Level::Edits,
        _ => Level::Ask,
    }
}

/// The level of a Codex turn, from its approval policy and sandbox.
pub fn codex_level(turn: &Value) -> Level {
    let sandbox = turn.at("sandbox_policy").s("type");
    if matches!(sandbox, "workspace-write" | "danger-full-access") && turn.s("approval_policy") != "untrusted" {
        Level::Auto
    } else {
        Level::Ask
    }
}

/// `low | medium | high | xhigh | max`, or nothing.
pub fn normalize_effort(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "low" | "minimal" => Some("low"),
        "medium" => Some("medium"),
        "high" => Some("high"),
        "xhigh" | "extra-high" => Some("xhigh"),
        "max" => Some("max"),
        _ => None,
    }
}

/// Command-line options that give a Claude / Codex member its model, effort and permissions, for
/// its first turn and every later one.
pub fn cli_options(provider: &str, member: &Value, shared_dir: &str) -> Vec<String> {
    let level = Level::parse(member.s("permission"));
    let mut out: Vec<String> = Vec::new();
    let mut add = |items: &[&str]| out.extend(items.iter().map(|s| s.to_string()));
    if provider == "codex" {
        if let Some(m) = member.opt_s("model") {
            add(&["-m", m]);
        }
        if let Some(e) = member.opt_s("effort") {
            add(&["-c", &format!("model_reasoning_effort=\"{}\"", if e == "max" { "xhigh" } else { e })]);
        }
        // Codex has no "ask before everything": a read-only sandbox makes every change a request.
        add(&["-c", if level == Level::Ask { "sandbox_mode=\"read-only\"" } else { "sandbox_mode=\"workspace-write\"" }]);
        add(&["-c", &format!("sandbox_workspace_write.writable_roots={}", json!([shared_dir]))]);
        add(&["-c", "approval_policy=\"on-request\""]);
    } else {
        if let Some(m) = member.opt_s("model") {
            add(&["--model", m]);
        }
        if let Some(e) = member.opt_s("effort") {
            add(&["--effort", e]);
        }
        add(&["--allowedTools", "mcp__edgedock__edgedock_team", "--add-dir", shared_dir, "--permission-mode"]);
        add(&[match level {
            Level::Ask => "manual",
            Level::Edits => "acceptEdits",
            Level::Auto => "auto",
        }]);
    }
    out
}

/// Gives an Antigravity message config the member's model and effort. `models` is
/// the app's own list (`[{label, model}]`), whose labels end in the effort: "Gemini … (High)".
pub fn apply_to_agy_config(config: &mut Value, member: &Value, models: &[(String, String)]) {
    let current = config.at("plannerConfig").s("planModel").to_string();
    let split = |label: &str| -> (String, String) {
        match label.rsplit_once(" (") {
            Some((name, rest)) => (name.to_ascii_lowercase(), rest.trim_end_matches(')').to_ascii_lowercase()),
            None => (label.to_ascii_lowercase(), String::new()),
        }
    };
    let now = models.iter().find(|(_, id)| *id == current).map(|(l, _)| split(l));
    let family = match member.opt_s("model").map(|m| split(m).0) {
        Some(want) => models.iter().map(|(l, _)| split(l).0).find(|name| name.contains(&want)),
        None => now.as_ref().map(|n| n.0.clone()),
    };
    if let Some(family) = family {
        let efforts: Vec<&str> = match member.opt_s("effort") {
            Some("max") | Some("xhigh") => vec!["xhigh", "high"],
            Some(e) => vec![e],
            None => now.as_ref().map(|n| vec![n.1.as_str()]).unwrap_or_default(),
        };
        let of_family = || models.iter().filter(|(l, _)| split(l).0 == family);
        let pick = efforts.iter().find_map(|e| of_family().find(|(l, _)| split(l).1 == *e)).or_else(|| {
            // No such effort for it: keep what it has, unless another model was asked for.
            member.opt_s("model").and_then(|_| of_family().next())
        });
        if let Some((_, id)) = pick {
            config["plannerConfig"]["planModel"] = json!(id);
        }
    }
}

// ── who answers a request ──

/// Whether the lead may answer this request itself.
pub fn lead_may_decide(lead: Level, tool: &str, input: &Value, cwd: &str, roots: &[&str]) -> bool {
    match kind_of(tool, input, cwd, roots) {
        Kind::Read => true,
        Kind::Edit => lead >= Level::Edits,
        Kind::Command => lead >= Level::Auto,
        Kind::UserOnly => false,
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Kind {
    Read,
    Edit,
    Command,
    UserOnly,
}

fn kind_of(tool: &str, input: &Value, cwd: &str, roots: &[&str]) -> Kind {
    let path = || {
        ["file_path", "notebook_path", "path", "TargetFile", "AbsolutePath"].iter().find_map(|k| input.opt_s(k)).map(str::to_string)
    };
    match tool {
        "Read" | "Glob" | "Grep" | "LS" | "read_file" => match path() {
            Some(p) if !inside(&p, cwd, roots) => Kind::UserOnly,
            None if tool == "Read" || tool == "read_file" => Kind::UserOnly,
            _ => Kind::Read,
        },
        "Edit" | "Write" | "MultiEdit" | "NotebookEdit" | "write_file" | "edit_file" => match path() {
            Some(p) if inside(&p, cwd, roots) => Kind::Edit,
            _ => Kind::UserOnly,
        },
        "apply_patch" => {
            let text = ["command", "input", "patch"].iter().find_map(|k| input.opt_s(k)).unwrap_or("");
            let files: Vec<&str> = text
                .lines()
                .filter_map(|l| ["*** Add File: ", "*** Update File: ", "*** Move to: "].iter().find_map(|p| l.strip_prefix(p)))
                .collect();
            if files.is_empty() || text.contains("*** Delete File") || files.iter().any(|f| !inside(f.trim(), cwd, roots)) {
                Kind::UserOnly
            } else {
                Kind::Edit
            }
        }
        "Bash" | "shell" | "exec_command" | "run_command" => {
            let command = ["command", "cmd", "CommandLine"].iter().find_map(|k| match input.at(k) {
                Value::String(s) => Some(s.clone()),
                Value::Array(a) => Some(a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" ")),
                _ => None,
            });
            match command {
                Some(c) if ordinary_command(&c, cwd, roots) => Kind::Command,
                _ => Kind::UserOnly,
            }
        }
        t if t.starts_with("mcp__edgedock__") => Kind::Read,
        _ => Kind::UserOnly,
    }
}

/// Whether `path` stays inside one of `roots` and is not a settings or secrets file.
fn inside(path: &str, cwd: &str, roots: &[&str]) -> bool {
    if path.starts_with('~') || path.contains('$') || sensitive(path) {
        return false;
    }
    let full = if Path::new(path).is_absolute() { PathBuf::from(path) } else { Path::new(cwd).join(path) };
    if full.components().any(|c| c == Component::ParentDir) {
        return false;
    }
    // A link inside the project may lead out of it: follow the part that exists.
    let mut real = full.clone();
    let mut rest: Vec<std::ffi::OsString> = Vec::new();
    while !real.exists() {
        match (real.file_name().map(|n| n.to_owned()), real.parent().map(Path::to_path_buf)) {
            (Some(n), Some(p)) => {
                rest.push(n);
                real = p;
            }
            _ => break,
        }
    }
    let mut real = real.canonicalize().unwrap_or(real);
    real.extend(rest.into_iter().rev());
    roots.iter().filter(|r| !r.is_empty()).any(|r| {
        let root = Path::new(r);
        real.starts_with(root.canonicalize().unwrap_or_else(|_| root.to_path_buf()))
    })
}

fn sensitive(path: &str) -> bool {
    let p = path.to_ascii_lowercase();
    [".env", ".git/", ".ssh", ".claude", ".codex", ".gemini", ".npmrc", ".netrc", "credential", "secret", "id_rsa", "token"]
        .iter()
        .any(|s| p.contains(s))
        || p.ends_with(".git")
}

/// A command that builds, tests or looks at things in the project. When in doubt: no.
fn ordinary_command(command: &str, cwd: &str, roots: &[&str]) -> bool {
    let mut text = command.trim();
    // Codex runs everything through a shell of its own.
    for shell in ["/bin/zsh -lc ", "/bin/bash -lc ", "bash -lc ", "zsh -lc ", "sh -c "] {
        if let Some(rest) = text.strip_prefix(shell) {
            text = rest.trim();
            break;
        }
    }
    if text.is_empty() || text.len() > 2000 || text.contains('`') || text.contains('\\') || text.contains("$") || text.contains("<(") || text.contains("<<") {
        return false;
    }
    // ". file" runs that file in the shell.
    if text.split(|c: char| ";|&\n(\"'".contains(c)).any(|part| part.trim_start().starts_with(". ")) {
        return false;
    }
    let words: Vec<&str> = text.split(|c: char| c.is_whitespace() || "\"'();|&<>=,{}".contains(c)).filter(|w| !w.is_empty()).collect();
    const NEVER: &[&str] = &[
        "rm", "rmdir", "unlink", "shred", "trash", "truncate", "dd", "sudo", "su", "doas", "chmod", "chown", "kill", "pkill", "killall",
        "curl", "wget", "ssh", "scp", "sftp", "rsync", "nc", "telnet", "ftp", "osascript", "open", "launchctl", "defaults", "crontab",
        "diskutil", "eval", "exec", "source", "xargs", "gh", "security", "brew", "docker", "kubectl", "sh", "bash", "zsh", "fish",
        "-delete", "-exec", "-execdir", "-c", "-e", "--eval", "publish", "unpublish", "deploy", "login", "logout", "release", "upload",
        "delete", "drop", "--force", "--global", "-g", "clean", "purge", "claude", "codex", "agy", "edgedock", "env", "printenv", "mv", "ln",
    ];
    for w in &words {
        let lower = w.to_ascii_lowercase();
        let name = lower.rsplit('/').next().unwrap_or("");
        if NEVER.contains(&lower.as_str()) || (lower.contains('/') && NEVER.contains(&name)) || lower.contains("://") || sensitive(w) {
            return false;
        }
        let pathlike = w.starts_with('/') || w.starts_with('~') || w.split('/').any(|p| p == "..");
        if pathlike && *w != "/dev/null" && !inside(w, cwd, roots) {
            return false;
        }
    }
    // git: only what looks at, or adds to, the member's own branch.
    words.iter().enumerate().filter(|(_, w)| **w == "git").all(|(i, _)| {
        matches!(
            words.get(i + 1).copied().unwrap_or(""),
            "status" | "diff" | "log" | "show" | "add" | "commit" | "blame" | "grep" | "ls-files" | "rev-parse"
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const CWD: &str = "/work/copy";
    const ROOTS: [&str; 2] = ["/work/copy", "/work/shared"];

    fn cmd(level: Level, c: &str) -> bool {
        lead_may_decide(level, "Bash", &json!({ "command": c }), CWD, &ROOTS)
    }

    #[test]
    fn ordinary_project_work_is_the_leads_to_answer() {
        for c in ["npm test", "cargo build --release", "ls -la src", "git diff", "git add . && git commit -m \"x y\"", "mkdir out", "python3 run.py > /work/shared/out.txt 2> /dev/null", "/bin/zsh -lc 'npm install'"] {
            assert!(cmd(Level::Auto, c), "{c}");
            assert!(!cmd(Level::Ask, c), "a lead that must ask itself can't answer: {c}");
            assert!(!cmd(Level::Edits, c), "{c}");
        }
        let edit = json!({ "file_path": "/work/copy/a.rs" });
        assert!(lead_may_decide(Level::Edits, "Edit", &edit, CWD, &ROOTS));
        assert!(!lead_may_decide(Level::Ask, "Edit", &edit, CWD, &ROOTS));
        assert!(lead_may_decide(Level::Ask, "Read", &edit, CWD, &ROOTS));
        assert!(lead_may_decide(Level::Auto, "apply_patch", &json!({ "command": "*** Begin Patch\n*** Update File: a.rs\n+x" }), CWD, &ROOTS));
    }

    #[test]
    fn anything_risky_or_unclear_is_the_users() {
        for c in [
            "rm -rf build", "/bin/rm a", "git push", "git -C /x push", "git reset --hard", "git checkout -- .", "touch /Users/me/x", "cat ~/.ssh/id_rsa",
            "cat ../other/a", "curl https://x.y", "npm publish", "echo $(rm a)", "echo `rm a`", "echo $HOME", "bash -c ls", "python3 -c 'x'", "find . -delete",
            "cat .env", "sudo ls", "gh pr merge", "bash -lc 'rm a'", "cat <<E\nx\nE", "x=rm; $x a", "", "ls\nrm a", "mv a /work/copy/b", "npm i -g x",
        ] {
            assert!(!cmd(Level::Auto, c), "{c}");
        }
        for (tool, input) in [
            ("Write", json!({ "file_path": "/etc/hosts" })),
            ("Write", json!({ "file_path": "/work/copy/../x" })),
            ("Write", json!({ "file_path": "/work/copy/.git/hooks/pre-commit" })),
            ("Write", json!({ "file_path": "/work/copy/.claude/settings.json" })),
            ("Edit", json!({})),
            ("apply_patch", json!({ "command": "*** Delete File: a.rs" })),
            ("apply_patch", json!({ "command": "*** Update File: /etc/hosts" })),
            ("mcp__mail__send", json!({})),
            ("WebFetch", json!({ "url": "https://x.y" })),
            ("Bash", json!({ "command": 3 })),
        ] {
            assert!(!lead_may_decide(Level::Auto, tool, &input, CWD, &ROOTS), "{tool} {input}");
        }
    }

    #[test]
    fn a_link_out_of_the_project_does_not_count_as_inside() {
        let dir = std::env::temp_dir().join(crate::util::uid("rules"));
        std::fs::create_dir_all(dir.join("p")).unwrap();
        std::fs::create_dir_all(dir.join("other")).unwrap();
        std::os::unix::fs::symlink(dir.join("other"), dir.join("p/link")).unwrap();
        let p = dir.join("p").to_string_lossy().into_owned();
        assert!(inside("new/file.txt", &p, &[&p]));
        assert!(!inside("link/file.txt", &p, &[&p]));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn options_carry_model_effort_and_permission() {
        let m = json!({ "permission": "ask", "effort": "max", "model": "m1" });
        let codex = cli_options("codex", &m, "/s").join(" ");
        assert!(codex.contains("-m m1") && codex.contains("effort=\"xhigh\"") && codex.contains("read-only"));
        let claude = cli_options("claude", &m, "/s").join(" ");
        assert!(claude.contains("--model m1 --effort max") && claude.ends_with("--permission-mode manual"));
        assert!(cli_options("claude", &json!({ "permission": "auto" }), "/s").join(" ").ends_with("--permission-mode auto"));
        // Nothing said: the safest.
        assert!(cli_options("claude", &json!({}), "/s").join(" ").ends_with("manual"));

        let models: Vec<(String, String)> = [("Neon (High)", "A"), ("Neon (Low)", "B"), ("Opus 5 (High)", "C"), ("Opus 5 (Low)", "D")]
            .iter()
            .map(|(l, i)| (l.to_string(), i.to_string()))
            .collect();
        let mut c = json!({ "plannerConfig": { "planModel": "A" } });
        apply_to_agy_config(&mut c, &json!({ "effort": "low", "permission": "auto" }), &models);
        assert_eq!(c.at("plannerConfig").s("planModel"), "B");
        apply_to_agy_config(&mut c, &json!({ "model": "opus", "effort": "xhigh" }), &models);
        assert_eq!(c.at("plannerConfig").s("planModel"), "C");
    }
}
