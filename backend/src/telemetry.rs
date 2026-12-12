//! Real local quota/usage collection (port of `server/local-telemetry.mjs`).
#![allow(unused_variables)]
use crate::store::Store;
use serde_json::Value;

pub fn collect_local_telemetry(options: &Value) -> Value { todo!() }
pub fn sync_local_telemetry_into_store(store: &mut Store, options: &Value) -> Value { todo!() }
