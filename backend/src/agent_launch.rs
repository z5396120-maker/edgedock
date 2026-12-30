//! How EdgeDock starts another program's agent (Claude, Codex, Antigravity, a custom CLI).
//!
//! * macOS counts what a program does towards the app that started it. An agent that searched the
//!   whole home folder made macOS ask for Photos, Contacts and the like in EdgeDock's name, and a
//!   "yes" then held for everything EdgeDock starts. So an agent is started as its own
//!   responsible program: macOS asks in the agent's name, and EdgeDock's permissions are not
//!   handed on.
//! * It is told to look only inside the project, and Claude is refused searches of the whole home
//!   folder or disk and reads of personal folders.

use std::ffi::{c_char, c_int, c_short, c_void, CString, OsStr};
use std::os::unix::ffi::OsStringExt;
use std::path::Path;
use std::process::Command;

use crate::util::{home_dir, tr};

/// `edgedock <this> <program> [args…]`: becomes `<program>`, responsible for itself.
pub const SUBCOMMAND: &str = "run-as-itself";

/// A `Command` for `bin` that macOS does not count as EdgeDock. The process keeps its pid, so it
/// can be waited for and stopped as usual.
pub fn command(bin: impl AsRef<OsStr>) -> Command {
    let bin = bin.as_ref();
    let own = std::env::current_exe().ok().filter(|p| p.file_name() == Some(OsStr::new("edgedock")) && p.is_file());
    match own {
        // A missing program must still fail to start, not start and then fail.
        Some(own) if Path::new(bin).is_file() => {
            let mut cmd = Command::new(own);
            cmd.arg(SUBCOMMAND).arg(bin);
            cmd
        }
        _ => Command::new(bin),
    }
}

extern "C" {
    fn posix_spawnattr_init(attr: *mut *mut c_void) -> c_int;
    fn posix_spawnattr_setflags(attr: *mut *mut c_void, flags: c_short) -> c_int;
    fn posix_spawnattr_setsigdefault(attr: *mut *mut c_void, set: *const u32) -> c_int;
    fn posix_spawn(
        pid: *mut c_int,
        path: *const c_char,
        actions: *const c_void,
        attr: *const *mut c_void,
        argv: *const *const c_char,
        envp: *const *const c_char,
    ) -> c_int;
    fn dlsym(handle: *mut c_void, name: *const c_char) -> *mut c_void;
    static environ: *const *const c_char;
}

const POSIX_SPAWN_SETSIGDEF: c_short = 0x04;
const POSIX_SPAWN_SETEXEC: c_short = 0x40;
const SIGPIPE: u32 = 13;
const RTLD_DEFAULT: *mut c_void = -2isize as *mut c_void;

/// The subcommand itself. Returns only when the program could not be started.
pub fn run() -> i32 {
    let args: Vec<CString> = std::env::args_os().skip(2).filter_map(|a| CString::new(a.into_vec()).ok()).collect();
    let Some(program) = args.first() else {
        eprintln!("usage: edgedock {SUBCOMMAND} <program> [args]");
        return 2;
    };
    let mut argv: Vec<*const c_char> = args.iter().map(|a| a.as_ptr()).collect();
    argv.push(std::ptr::null());
    // SAFETY: `argv` and `environ` are null-terminated arrays of C strings that outlive the call,
    // and `attr` is initialised before use. The looked-up function has had this signature since
    // macOS 10.14; it is not in the public headers, so it is only used when present.
    let err = unsafe {
        let mut attr: *mut c_void = std::ptr::null_mut();
        posix_spawnattr_init(&mut attr);
        posix_spawnattr_setflags(&mut attr, POSIX_SPAWN_SETEXEC | POSIX_SPAWN_SETSIGDEF);
        // Rust ignores SIGPIPE in this process; the program must not inherit that.
        posix_spawnattr_setsigdefault(&mut attr, &(1u32 << (SIGPIPE - 1)));
        let disclaim = dlsym(RTLD_DEFAULT, c"responsibility_spawnattrs_setdisclaim".as_ptr());
        if disclaim.is_null() {
            eprintln!("edgedock: this macOS can't start a program under its own name");
        } else {
            let disclaim: extern "C" fn(*mut *mut c_void, c_int) -> c_int = std::mem::transmute(disclaim);
            disclaim(&mut attr, 1);
        }
        posix_spawn(std::ptr::null_mut(), program.as_ptr(), std::ptr::null(), &attr, argv.as_ptr(), environ)
    };
    eprintln!("{}: {}", program.to_string_lossy(), std::io::Error::from_raw_os_error(err));
    127
}

/// What every agent EdgeDock starts is told about where it may look.
pub fn scope_rule() -> &'static str {
    tr(
        "信息安全：只在当前项目文件夹和任务里明确给出的路径中查找和读取。不要搜索或遍历整个个人文件夹、整个硬盘或其他项目，也不要打开照片、通讯录、日历、邮件、信息或其他 App 的数据。需要的东西不在项目里时，说明缺什么，由用户决定。",
        "Privacy: search and read only inside the current project folder and paths the task names. Don't search or walk the whole home folder, the whole disk or other projects, and don't open photos, contacts, calendars, mail, messages or other apps' data. If something you need isn't in the project, say what is missing and let the user decide.",
    )
}

/// Folders with personal data that no coding task needs, relative to the home folder.
const PERSONAL: [&str; 11] = [
    "Pictures",
    "Movies",
    "Music",
    "Library/Messages",
    "Library/Mail",
    "Library/Calendars",
    "Library/Application Support/AddressBook",
    "Library/Safari",
    "Library/Cookies",
    "Library/Containers",
    "Library/Group Containers",
];

/// Claude's own deny rules for the above. They hold in every permission mode.
fn claude_denied(home: &str, cwd: &str) -> Vec<String> {
    let mut out = Vec::new();
    let homes = ["~".to_string(), "~/".into(), "$HOME".into(), "\"$HOME\"".into(), "$HOME/".into(), home.to_string(), format!("{home}/")];
    let roots = ["/".to_string(), "/Users".into(), "/Users/".into()];
    for place in homes.iter().chain(&roots) {
        for tool in ["find", "fd", "tree", "du", "ls -R", "mdfind -onlyin"] {
            out.push(format!("Bash({tool} {place})"));
            out.push(format!("Bash({tool} {place} *)"));
        }
    }
    // The place comes last here. Not for "/", which is ordinary text in a search.
    for place in &homes {
        for tool in ["grep", "rg", "fd", "find -L", "find -H", "find -x"] {
            out.push(format!("Bash({tool} * {place})"));
            out.push(format!("Bash({tool} * {place} *)"));
        }
    }
    for dir in PERSONAL {
        // A project kept in one of them stays readable.
        if !Path::new(cwd).starts_with(Path::new(home).join(dir)) {
            out.push(format!("Read(~/{dir}/**)"));
        }
    }
    out
}

/// Claude options for one background turn. `extra` is what else its system prompt should say.
/// Ends with an option that takes one value, so a prompt may follow.
pub fn claude_args(cwd: &str, extra: &str) -> Vec<String> {
    let mut out = vec!["--disallowedTools".to_string()];
    out.extend(claude_denied(&home_dir().to_string_lossy(), cwd));
    out.push("--append-system-prompt".into());
    out.push(if extra.is_empty() { scope_rule().to_string() } else { format!("{extra}\n{}", scope_rule()) });
    out
}

/// Codex options (after `exec` / `exec resume`). Codex has one place for such instructions; the
/// user's own, if there are any, are kept.
pub fn codex_args() -> Vec<String> {
    let home = std::env::var_os("CODEX_HOME").map(Into::into).unwrap_or_else(|| home_dir().join(".codex"));
    let config = std::fs::read_to_string(home.join("config.toml")).unwrap_or_default();
    codex_args_with(&config)
}

fn codex_args_with(config: &str) -> Vec<String> {
    if config.lines().any(|l| l.trim_start().starts_with("developer_instructions")) {
        return Vec::new();
    }
    // A JSON string is also a TOML string.
    vec!["-c".into(), format!("developer_instructions={}", serde_json::json!(scope_rule()))]
}

/// Added to "it did not finish": an agent waiting for a macOS prompt of its own looks like that.
pub fn folder_hint(cwd: &Path) -> &'static str {
    let home = home_dir();
    if ["Documents", "Desktop", "Downloads"].iter().any(|d| cwd.starts_with(home.join(d))) {
        return tr("。可能在等 macOS 的权限弹窗：弹窗上写的是这个 AI 工具的名字，允许后再叫一次", ". It may be waiting for a macOS permission prompt in that AI tool's name: allow it, then try again");
    }
    ""
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn denies_whole_home_searches_but_not_the_project() {
        let denied = claude_denied("/Users/me", "/Users/me/Projects/app");
        for rule in ["Bash(find ~ *)", "Bash(find / *)", "Bash(find /Users/me *)", "Bash(grep * ~ *)", "Read(~/Pictures/**)"] {
            assert!(denied.iter().any(|d| d == rule), "{rule}");
        }
        assert!(!denied.iter().any(|d| d.contains("Projects")));
        // A project inside a personal folder can still be read.
        let denied = claude_denied("/Users/me", "/Users/me/Movies/app");
        assert!(!denied.iter().any(|d| d.contains("Movies")));
        assert!(denied.iter().any(|d| d.contains("Pictures")));
    }

    #[test]
    fn prompt_can_follow_the_claude_options() {
        let args = claude_args("/tmp", "first");
        assert_eq!(args[args.len() - 2], "--append-system-prompt");
        assert!(args[args.len() - 1].starts_with("first\n"));
    }

    #[test]
    fn keeps_the_users_codex_instructions() {
        assert!(codex_args_with("developer_instructions = \"mine\"\n").is_empty());
        let args = codex_args_with("model = \"x\"\n");
        assert_eq!(args[0], "-c");
        assert!(args[1].starts_with("developer_instructions=\""));
    }
}
