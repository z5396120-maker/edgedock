//! Cache-aware master/sub-agent dispatch advisor (port of `server/cache-dispatch.mjs`).
#![allow(unused_variables)]
use serde_json::Value;

/// `options` is the JS options object (`routing`, `difficulty`, `title`, `filesCount`, `cMain`, ...).
pub fn evaluate_cache_dispatch(state: &Value, options: &Value) -> Value { todo!() }
