//! Difficulty-tiered sub-agent model routing (port of `server/model-router.mjs`).
#![allow(unused_variables)]
use serde_json::Value;

pub fn classify_model_tier(model_name: &str) -> &'static str { todo!() }
pub fn infer_provider_peer(model_name: &str, provider: &str) -> String { todo!() }
pub fn compute_quota_headroom(quota: &Value) -> Value { todo!() }
/// JS default for `difficulty` was `"medium"`; pass `""` for the default.
pub fn recommend_sub_agent_routing(state: &Value, difficulty: &str) -> Value { todo!() }
pub fn compact_routing_for_mcp(state: &Value) -> Value { todo!() }
