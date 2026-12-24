//! Opening a Claude session the Claude app does not have yet.
//!
//! The app refuses a session from outside while something else still runs it, and says nothing.
//! So a click on such a session is kept: it opens by itself when the run ends. What became of
//! the click is on the session's agent, as `openNotice: { state, text }`:
//! `waiting` (a second click cancels), `terminal`, or `failed`.

use crate::session_sync::{claude_held, claude_in_desktop, native_open_url, ClaudeHeld};
use crate::store::{Shared, Store};
use crate::util::V;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// The app gives up on a session that is still running after 5 s.
const IMPORT_WAIT: Duration = Duration::from_secs(12);

/// Sessions with a click being carried out: cancelling and clicking again must not open it twice.
static CARRYING: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

fn carrying() -> MutexGuard<'static, BTreeSet<String>> {
    CARRYING.lock().unwrap_or_else(|p| p.into_inner())
}

fn store_of(shared: &Shared) -> MutexGuard<'_, Store> {
    shared.lock().unwrap_or_else(|p| p.into_inner())
}

fn notice<'a>(state: &'a Value, sid: &str) -> &'a str {
    state.arr("agents").iter().find(|a| a.s("sessionId") == sid).map(|a| a.at("openNotice").s("state")).unwrap_or("")
}

/// Sets (or with `None` removes) the notice; false when the board no longer has the session.
fn set_notice(store: &mut Store, sid: &str, value: Option<(&str, &str)>) -> bool {
    let mut found = false;
    for agent in store.state.arr_mut("agents").iter_mut().filter(|a| a.s("sessionId") == sid) {
        found = true;
        match value {
            Some((state, text)) => agent.set("openNotice", json!({ "state": state, "text": text })),
            None => {
                agent.del("openNotice");
            }
        }
    }
    if found {
        store.broadcast_state();
    }
    found
}

fn open(url: &str) -> bool {
    std::process::Command::new("/usr/bin/open").arg(url).status().is_ok_and(|s| s.success())
}

/// What a click does when the session is not simply opened: `None` for every session its app
/// already has. Otherwise the answer to send back.
pub fn instead(shared: &Shared, sid: &str) -> Option<Value> {
    if sid.is_empty() || sid.starts_with("codex-") || sid.starts_with("agy-") || claude_in_desktop(sid) {
        return None;
    }
    let url = native_open_url(sid)?;
    let held = claude_held(sid);
    let mut store = store_of(shared);
    if notice(&store.state, sid) == "waiting" {
        set_notice(&mut store, sid, None);
        return Some(json!({ "ok": false, "state": "cancelled" }));
    }
    match held {
        Some(ClaudeHeld::Terminal) => {
            let text = crate::util::tr(
                "它正在终端里开着，Claude App 打不开。先在终端里退出它，再点一次",
                "It is open in a terminal, so the Claude app can't take it. Quit it there, then click again",
            );
            set_notice(&mut store, sid, Some(("terminal", text)));
            Some(json!({ "ok": false, "state": "terminal", "reason": text }))
        }
        held => {
            let waits = held.is_some();
            if waits {
                let text = crate::util::tr(
                    "它还在后台干活，Claude App 要等它做完才能打开。做完会自动打开",
                    "It is still working in the background. The Claude app can only open it once it is done; that will happen by itself",
                );
                set_notice(&mut store, sid, Some(("waiting", text)));
            } else {
                set_notice(&mut store, sid, None);
            }
            drop(store);
            let (shared, sid) = (shared.clone(), sid.to_string());
            if carrying().insert(sid.clone()) {
                std::thread::spawn(move || {
                    bring_in(&shared, &sid, &url, waits);
                    carrying().remove(&sid);
                });
            }
            Some(json!({ "ok": !waits, "state": if waits { "waiting" } else { "opening" } }))
        }
    }
}

fn bring_in(shared: &Shared, sid: &str, url: &str, waits: bool) {
    if waits {
        while claude_held(sid).is_some() {
            std::thread::sleep(Duration::from_secs(1));
            if notice(&store_of(shared).state, sid) != "waiting" {
                return; // cancelled, or the session left the board
            }
        }
        // Cancelled in the last second?
        if notice(&store_of(shared).state, sid) != "waiting" {
            return;
        }
        set_notice(&mut store_of(shared), sid, None);
    }
    let sent = open(url);
    let started = Instant::now();
    while sent && started.elapsed() < IMPORT_WAIT {
        if claude_in_desktop(sid) {
            return;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    let text = crate::util::tr("Claude App 没有打开它。可以再点一次", "The Claude app did not open it. You can click again");
    set_notice(&mut store_of(shared), sid, Some(("failed", text)));
}

/// Clicks are not kept over a restart.
pub fn clear_on_start(store: &mut Store) {
    for agent in store.state.arr_mut("agents") {
        agent.del("openNotice");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_notice_lives_on_the_session_and_not_over_a_restart() {
        let mut store = Store::in_memory(crate::store::create_seed_state());
        store.state.arr_mut("agents").push(json!({ "id": "a", "sessionId": "s1" }));
        assert!(set_notice(&mut store, "s1", Some(("waiting", "x"))));
        assert!(!set_notice(&mut store, "gone", Some(("waiting", "x"))));
        assert_eq!(notice(&store.state, "s1"), "waiting");
        assert_eq!(notice(&store.state, "gone"), "");
        clear_on_start(&mut store);
        assert_eq!(notice(&store.state, "s1"), "");
    }
}
