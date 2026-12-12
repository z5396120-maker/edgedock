//! Three-client agent bus (port of `server/agent-bus.mjs`).
#![allow(unused_variables)]
use crate::store::{Shared, Store};
use serde_json::Value;
use std::path::PathBuf;

pub fn get_peers_file_path() -> PathBuf { todo!() }
pub fn load_custom_peers() -> Vec<Value> { todo!() }
/// `peers` is the JS array (anything else is an error or treated as empty, as in JS).
pub fn save_custom_peers(peers: &Value) -> Result<(), String> { todo!() }
pub fn normalize_peer(name: &str) -> String { todo!() }
pub fn get_bus_capabilities() -> Value { todo!() }
/// Async in JS (may wake a peer CLI / call a custom HTTP peer). Must not hold the store lock
/// while blocking.
pub fn send_bus_message(shared: &Shared, payload: &Value) -> Result<Value, String> { todo!() }
/// `opts`: `{ peer, unreadOnly = true, markRead = true, limit = 20, sinceId }`.
pub fn read_bus_inbox(store: &mut Store, opts: &Value) -> Value { todo!() }
/// `opts`: `{ peer, limit = 40 }`.
pub fn list_bus_messages(store: &Store, opts: &Value) -> Value { todo!() }
