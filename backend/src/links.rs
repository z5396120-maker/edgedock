//! Opening the links and file paths written in a conversation. Messages come from agents, so a
//! click only ever opens what the message on the board really says, and never runs anything:
//! scripts open as text, apps and installers are shown in Finder.

use crate::util::{tr, V};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, PartialEq)]
pub enum Target {
    Web(String),
    /// Opened with its usual app.
    File(PathBuf),
    /// Opened in the text editor: its usual app might run it.
    Text(PathBuf),
    /// Shown in Finder.
    Reveal(PathBuf),
}

const SCRIPTS: &[&str] = &[
    "sh", "zsh", "bash", "fish", "csh", "command", "tool", "py", "pyw", "rb", "pl", "php", "applescript",
];
const RUNS: &[&str] = &[
    "app", "pkg", "mpkg", "dmg", "iso", "jar", "scpt", "scptd", "workflow", "action", "shortcut", "terminal", "inetloc",
    "fileloc", "webloc", "url", "mobileconfig", "prefpane", "saver", "osax", "kext", "plugin", "bundle", "vsix", "exe",
];

fn judge(path: &Path) -> Target {
    // What a link points at counts, not what the link is called.
    let real = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let ext = real.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    if RUNS.contains(&ext.as_str()) {
        return Target::Reveal(real);
    }
    if real.is_file() {
        if SCRIPTS.contains(&ext.as_str()) {
            return Target::Text(real);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let runs = real.metadata().map(|m| m.permissions().mode() & 0o111 != 0).unwrap_or(true);
            if ext.is_empty() && runs {
                return Target::Reveal(real);
            }
        }
    }
    Target::File(real)
}

/// The file a written path means: as it stands, without its line (`:12`, `:12:3`, `#L12`), or
/// with its `%20`s decoded.
fn existing(raw: &str, base: Option<&str>, home: &Path) -> Option<PathBuf> {
    let place = |p: &str| -> Option<PathBuf> {
        if p.is_empty() {
            None
        } else if let Some(rest) = p.strip_prefix("~/") {
            Some(home.join(rest))
        } else if p.starts_with('/') {
            Some(PathBuf::from(p))
        } else {
            base.filter(|b| b.starts_with('/')).map(|b| Path::new(b).join(p))
        }
    };
    let mut line = raw.split('#').next().unwrap_or(raw);
    for _ in 0..2 {
        if let Some((head, tail)) = line.rsplit_once(':') {
            if !tail.is_empty() && tail.chars().all(|c| c.is_ascii_digit() || c == '-') {
                line = head;
            }
        }
    }
    let decoded = [raw, line].map(|p| crate::http::percent_decode(p, false));
    let found = [raw, line, &decoded[0], &decoded[1]].into_iter().filter_map(place).find(|p| p.exists());
    found
}

/// What opening `link`, written in the message `message_id`, does.
pub fn resolve(state: &Value, message_id: &str, link: &str, home: &Path) -> Result<Target, String> {
    Ok(match locate(state, message_id, link, home)? {
        Place::Web(url) => Target::Web(url),
        Place::File(p) => judge(&p),
    })
}

/// "Show in Finder" for a link to a file.
pub fn reveal(state: &Value, message_id: &str, link: &str, home: &Path) -> Result<Target, String> {
    Ok(match locate(state, message_id, link, home)? {
        Place::Web(url) => Target::Web(url),
        Place::File(p) => Target::Reveal(p),
    })
}

/// The text "copy" puts on the clipboard: the address, or the file's full path.
pub fn copy_text(state: &Value, message_id: &str, link: &str, home: &Path) -> Result<String, String> {
    Ok(match locate(state, message_id, link, home)? {
        Place::Web(url) => url.strip_prefix("mailto:").unwrap_or(&url).to_string(),
        Place::File(p) => p.to_string_lossy().into_owned(),
    })
}

enum Place {
    Web(String),
    File(PathBuf),
}

fn locate(state: &Value, message_id: &str, link: &str, home: &Path) -> Result<Place, String> {
    let message = state.arr("masterMessages").iter().find(|m| m.s("id") == message_id);
    let Some(message) = message.filter(|m| !link.trim().is_empty() && m.s("content").contains(link)) else {
        return Err(tr("这条消息已经不在看板上了", "This message is no longer on the board").to_string());
    };
    let lower = link.to_ascii_lowercase();
    if ["http://", "https://", "mailto:"].iter().any(|p| lower.starts_with(p)) {
        return Ok(Place::Web(link.to_string()));
    }
    let path = if lower.starts_with("file://") {
        let rest = &link["file://".len()..];
        rest.strip_prefix("localhost").unwrap_or(rest)
    } else {
        link
    };
    let track = state.arr("tracks").iter().find(|t| {
        (message.t("sessionId") && t.s("sessionId") == message.s("sessionId"))
            || (message.t("relatedTrackId") && t.s("id") == message.s("relatedTrackId"))
    });
    let base = track.and_then(|t| t.at("harnessSession").opt_s("cwd").or_else(|| t.opt_s("cwd")));
    existing(path, base, home)
        .map(Place::File)
        .ok_or_else(|| tr("找不到这个文件，可能已经移动或删除", "File not found; it may have been moved or deleted").to_string())
}

pub fn open(target: &Target) -> bool {
    let mut cmd = Command::new("/usr/bin/open");
    match target {
        Target::Web(url) => cmd.arg(url),
        Target::File(p) => cmd.arg(p),
        Target::Text(p) => cmd.arg("-t").arg(p),
        Target::Reveal(p) => cmd.arg("-R").arg(p),
    };
    cmd.status().map(|s| s.success()).unwrap_or(false)
}

/// Puts `text` on the clipboard. (The rail's page may only do so within the click itself, which
/// is over by the time the full path is known.)
pub fn copy(text: &str) -> bool {
    use std::io::Write;
    // Without a UTF-8 locale pbcopy garbles Chinese names; an app started from Finder has none.
    let child = Command::new("/usr/bin/pbcopy").env("LC_ALL", "en_US.UTF-8").stdin(std::process::Stdio::piped()).spawn();
    let Ok(mut child) = child else { return false };
    let wrote = child.stdin.take().is_some_and(|mut i| i.write_all(text.as_bytes()).is_ok());
    child.wait().map(|s| s.success()).unwrap_or(false) && wrote
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;

    #[test]
    fn a_click_opens_what_the_message_says_and_never_runs_it() {
        let dir = std::env::temp_dir().join(format!("edgedock-links-{}", std::process::id()));
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::create_dir_all(dir.join("Evil.app")).unwrap();
        for f in ["src/a.ts", "净化 图.png", "run.command", "s.py"] {
            fs::write(dir.join(f), "x").unwrap();
        }
        std::os::unix::fs::symlink(dir.join("run.command"), dir.join("notes.txt")).unwrap();
        fs::write(dir.join("tool"), "x").unwrap();
        fs::set_permissions(dir.join("tool"), std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        let root = dir.canonicalize().unwrap();
        let d = root.to_string_lossy().into_owned();
        let links = [
            "https://example.com/a?b=1".to_string(),
            "src/a.ts:12".into(),
            "src/a.ts#L3".into(),
            format!("file://{d}/%E5%87%80%E5%8C%96%20%E5%9B%BE.png"),
            format!("{d}/净化 图.png"),
            "~/src/a.ts".into(),
            "run.command".into(),
            "notes.txt".into(),
            "s.py".into(),
            "Evil.app".into(),
            "tool".into(),
            "gone.md".into(),
            "javascript:alert(1)".into(),
        ];
        let state = json!({
            "masterMessages": [{"id": "m1", "sessionId": "s1", "content": links.join(" | ")}],
            "tracks": [{"id": "t1", "sessionId": "s1", "harnessSession": {"cwd": d}}],
        });
        let go = |l: &str| resolve(&state, "m1", l, &root);
        assert_eq!(go(&links[0]), Ok(Target::Web(links[0].clone())));
        for i in [1, 2, 5] {
            assert_eq!(go(&links[i]), Ok(Target::File(root.join("src/a.ts"))), "{}", links[i]);
        }
        for i in [3, 4] {
            assert_eq!(go(&links[i]), Ok(Target::File(root.join("净化 图.png"))));
        }
        for i in [6, 7] {
            assert_eq!(go(&links[i]), Ok(Target::Text(root.join("run.command"))));
        }
        assert_eq!(go("s.py"), Ok(Target::Text(root.join("s.py"))));
        assert_eq!(go("Evil.app"), Ok(Target::Reveal(root.join("Evil.app"))));
        assert_eq!(go("tool"), Ok(Target::Reveal(root.join("tool"))));
        let copied = |l: &str| copy_text(&state, "m1", l, &root);
        assert_eq!(copied("src/a.ts:12"), Ok(format!("{d}/src/a.ts")));
        assert_eq!(copied(&links[3]), Ok(format!("{d}/净化 图.png")));
        assert_eq!(copied(&links[0]), Ok(links[0].clone()));
        assert!(copied("/etc/hosts").is_err());
        assert_eq!(reveal(&state, "m1", "s.py", &root), Ok(Target::Reveal(root.join("s.py"))));
        assert!(go("gone.md").is_err());
        assert!(go("javascript:alert(1)").is_err());
        assert!(go("/etc/hosts").is_err(), "not in the message");
        assert!(resolve(&state, "other", &links[0], &root).is_err());
        fs::remove_dir_all(&dir).unwrap();
    }
}
