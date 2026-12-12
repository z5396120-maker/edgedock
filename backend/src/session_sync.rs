//! Zero-prompt discovery and sync of Antigravity / Claude / Codex sessions
//! (port of `server/session-sync.mjs`).
#![allow(unused_variables)]
use crate::store::Store;
use serde_json::Value;

pub fn is_ephemeral_temp_path(cwd: &str) -> bool { todo!() }
pub fn extract_conclusion_messages_from_claude_jsonl(jsonl_path: &str, max_messages: usize) -> Value { todo!() }
/// `options` is the JS options object (test overrides for home/session directories etc.).
pub fn sync_harness_session_into_store(store: &mut Store, options: &Value) -> Value { todo!() }
/// Blocking (`claude --resume ... -p`, up to 120s). Callers must not hold the store lock.
pub fn forward_chat_to_claude_session(harness_session: &Value, message: &str, options: &Value) -> Value { todo!() }
