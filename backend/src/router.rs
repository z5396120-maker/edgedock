//! Difficulty-tiered sub-agent model routing (port of `server/model-router.mjs`).
//!
//! One deliberate change from the JS: a model whose *official* remaining percentage is at or
//! below [`DEPLETED_PCT`] is never picked while a candidate with more headroom (or with an
//! unknown percentage) exists, whether or not quota balancing is enabled. See `usable_candidates`.

use crate::util::{num, to_num, truthy, V};
use regex::Regex;
use serde_json::{json, Map, Value};
use std::sync::OnceLock;

macro_rules! static_re {
    ($pat:expr) => {{
        static R: OnceLock<Regex> = OnceLock::new();
        R.get_or_init(|| Regex::new($pat).expect("valid static regex"))
    }};
}

/// Official remaining percentage at or below which a model counts as depleted.
pub const DEPLETED_PCT: f64 = 15.0;

/// JS `Math.round` (halves round towards +∞).
pub(crate) fn js_round(x: f64) -> f64 {
    (x + 0.5).floor()
}

/// JS `String(v)` for JSON values.
pub(crate) fn js_string(v: &Value) -> String {
    match v {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => match n.as_f64() {
            Some(f) => num(f).to_string(),
            None => n.to_string(),
        },
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .map(|i| if i.is_null() { String::new() } else { js_string(i) })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".to_string(),
    }
}

/// JS `String(v || '')`.
pub(crate) fn js_string_or_empty(v: &Value) -> String {
    if truthy(v) {
        js_string(v)
    } else {
        String::new()
    }
}

/// Note `mini` must start a word: the old pattern matched the "mini" inside "gemini" and so
/// classed every Gemini model as the cheapest tier.
pub fn classify_model_tier(model_name: &str) -> &'static str {
    let m = model_name.to_lowercase();
    if static_re!(r"(flash-lite|haiku|flash|(?:^|[^a-z])mini|nano|8b|7b|small)").is_match(&m) {
        return "simple";
    }
    if static_re!(r"(opus|fable|6\.2|(?-u:\b)o[134](?-u:\b)|(?-u:\b)pro(?-u:\b)|pro-max|70b|405b)")
        .is_match(&m)
    {
        return "complex";
    }
    "medium"
}

pub fn infer_provider_peer(model_name: &str, provider: &str) -> String {
    let m = format!("{model_name} {provider}").to_lowercase();
    if static_re!(r"(claude|fable|opus|sonnet|haiku|anthropic)").is_match(&m) {
        return "claude".to_string();
    }
    if static_re!(r"(gpt|codex|openai|(?-u:\b)o[134](?-u:\b))").is_match(&m) {
        return "codex".to_string();
    }
    if static_re!(r"(gemini|google)").is_match(&m) {
        return "gemini".to_string();
    }
    let p = if provider.is_empty() { "local" } else { provider };
    let p = p.trim().to_lowercase();
    if p.is_empty() {
        "local".to_string()
    } else {
        p
    }
}

/// `true` when the row carries an official (provider-reported) remaining percentage.
fn has_provider_pct(quota: &Value) -> bool {
    quota.opt_n("remainingPct").is_some()
}

pub fn compute_quota_headroom(quota: &Value) -> Value {
    if !quota.is_object() && !quota.is_array() {
        return num(50.0);
    }
    if let Some(pct) = quota.opt_n("remainingPct") {
        return num(js_round(pct).clamp(0.0, 100.0));
    }

    let label = js_string_or_empty(quota.at("remainingLabel"));
    let k_match = static_re!(r"(?i)(\d+(?:\.\d+)?)\s*K\s*tok").captures(&label);
    let m_match = static_re!(r"(?i)(\d+(?:\.\d+)?)\s*M\s*tok").captures(&label);
    let captured = |c: &regex::Captures| -> f64 {
        c.get(1).and_then(|g| g.as_str().parse::<f64>().ok()).unwrap_or(0.0)
    };
    let tokens_5h = if let Some(c) = m_match {
        captured(&c) * 1_000_000.0
    } else if let Some(c) = k_match {
        captured(&c) * 1_000.0
    } else {
        let raw = quota.at("usageLastHourTokens");
        if truthy(raw) {
            to_num(raw)
        } else {
            0.0
        }
    };
    if tokens_5h.is_nan() {
        // JS: Math.max(10, Math.min(95, NaN)) is NaN, which serialises as null.
        return Value::Null;
    }
    num(js_round(100.0 - (tokens_5h / 2_500_000.0) * 100.0).clamp(10.0, 95.0))
}

fn headroom_of(c: &Value) -> f64 {
    c.n("headroom")
}

/// First candidate with the highest headroom (JS: stable sort by headroom desc, take `[0]`).
fn max_headroom(pool: &[Value], idxs: &[usize]) -> Option<usize> {
    let mut best: Option<usize> = None;
    for &i in idxs {
        match best {
            Some(b) if headroom_of(&pool[i]) <= headroom_of(&pool[b]) => {}
            _ => best = Some(i),
        }
    }
    best
}

/// The headroom floor (the one behavioural fix over the JS): candidates whose official
/// percentage is at or below `DEPLETED_PCT` are dropped while anything else exists. When every
/// candidate is depleted, only those with the most headroom stay eligible.
fn usable_candidates(pool: &[Value]) -> Vec<usize> {
    let all: Vec<usize> = (0..pool.len()).collect();
    let viable: Vec<usize> = all
        .iter()
        .copied()
        .filter(|&i| !(pool[i].t("isProviderPct") && headroom_of(&pool[i]) <= DEPLETED_PCT))
        .collect();
    if !viable.is_empty() {
        return viable;
    }
    let top = all.iter().map(|&i| headroom_of(&pool[i])).fold(f64::NEG_INFINITY, f64::max);
    all.into_iter().filter(|&i| headroom_of(&pool[i]) >= top).collect()
}

fn pick_best_for_tier(
    pool: &[Value],
    candidates: &[usize],
    target_tier: &str,
    balance_enabled: bool,
) -> Option<usize> {
    if candidates.is_empty() {
        return None;
    }
    let of_tier = |list: &[usize], tier: &str| -> Vec<usize> {
        list.iter().copied().filter(|&i| pool[i].s("tier") == tier).collect()
    };

    if !balance_enabled {
        let exact = of_tier(candidates, target_tier);
        if !exact.is_empty() {
            return max_headroom(pool, &exact);
        }
        let order: [&str; 3] = match target_tier {
            "simple" => ["simple", "medium", "complex"],
            "complex" => ["complex", "medium", "simple"],
            _ => ["medium", "simple", "complex"],
        };
        for tier in order {
            let matching = of_tier(candidates, tier);
            if !matching.is_empty() {
                return max_headroom(pool, &matching);
            }
        }
        return candidates.first().copied();
    }

    // Balance mode: prioritize highest remaining headroom, avoiding <20% when healthier peers exist.
    let healthy: Vec<usize> =
        candidates.iter().copied().filter(|&i| headroom_of(&pool[i]) >= 20.0).collect();
    let active: Vec<usize> = if healthy.is_empty() { candidates.to_vec() } else { healthy };

    if target_tier == "simple" {
        let cheap: Vec<usize> = active
            .iter()
            .copied()
            .filter(|&i| pool[i].s("tier") == "simple" || pool[i].s("provider") == "Local")
            .collect();
        if !cheap.is_empty() {
            return max_headroom(pool, &cheap);
        }
    }
    if target_tier == "complex" {
        let strong: Vec<usize> = active
            .iter()
            .copied()
            .filter(|&i| matches!(pool[i].s("tier"), "complex" | "medium"))
            .collect();
        if !strong.is_empty() {
            return max_headroom(pool, &strong);
        }
    }
    // JS: sort by headroom desc, then tier match first; stable.
    let top = max_headroom(pool, &active)?;
    let top_headroom = headroom_of(&pool[top]);
    active
        .iter()
        .copied()
        .find(|&i| headroom_of(&pool[i]) == top_headroom && pool[i].s("tier") == target_tier)
        .or(Some(top))
}

/// Model names a quota row stands for. A legacy row is one model; a merged Claude row
/// (`mergedModels: [{ model, tokens5h }]`, `model` = the most-used one) stands for all of them,
/// sharing the row's headroom.
fn quota_models(q: &Value) -> Vec<Value> {
    let merged = q.arr("mergedModels");
    if merged.is_empty() {
        return vec![q.at("model").clone()];
    }
    let mut out: Vec<Value> = Vec::new();
    if truthy(q.at("model")) {
        out.push(q.at("model").clone());
    }
    for entry in merged {
        let name = if entry.is_string() { entry } else { entry.at("model") };
        let is_name = name.as_str().map(|s| !s.trim().is_empty()).unwrap_or(false);
        if is_name && !out.contains(name) {
            out.push(name.clone());
        }
    }
    if out.is_empty() {
        out.push(q.at("model").clone());
    }
    out
}

fn build_pool(state: &Value, custom_peers: &[Value]) -> Vec<Value> {
    let mut pool: Vec<Value> = Vec::new();
    for q in state.arr("modelQuotas") {
        let provider_raw = q.at("provider");
        let provider_str = js_string_or_empty(provider_raw);
        let headroom = compute_quota_headroom(q);
        let is_pct = has_provider_pct(q);
        let label = if truthy(q.at("remainingLabel")) { q.at("remainingLabel").clone() } else { json!("") };
        for (n, model) in quota_models(q).into_iter().enumerate() {
            let model_str = js_string_or_empty(&model);
            let peer = infer_provider_peer(&model_str, &provider_str);
            // Extra names of a merged row never duplicate a model that already has its own row.
            if n > 0 && pool.iter().any(|c| c.at("model") == &model && c.s("peer") == peer) {
                continue;
            }
            let mut c = Map::new();
            // JS `model: q.model`: an undefined model leaves the key out of the JSON.
            if q.get("model").is_some() || n > 0 || !model.is_null() {
                c.insert("model".into(), model.clone());
            }
            c.insert(
                "provider".into(),
                if truthy(provider_raw) { provider_raw.clone() } else { json!("Unknown") },
            );
            c.insert("peer".into(), json!(peer));
            c.insert("tier".into(), json!(classify_model_tier(&model_str)));
            c.insert("headroom".into(), headroom.clone());
            c.insert("isProviderPct".into(), json!(is_pct));
            c.insert("remainingLabel".into(), label.clone());
            pool.push(Value::Object(c));
        }
    }

    for lp in custom_peers {
        if matches!(lp.s("type"), "ollama" | "openai") {
            let model_name = if lp.t("model") { lp.at("model") } else { lp.at("name") };
            let peer_name = lp.at("name");
            if !pool.iter().any(|c| c.at("model") == model_name && c.at("peer") == peer_name) {
                pool.push(json!({
                    "model": model_name,
                    "provider": "Local",
                    "peer": peer_name,
                    "tier": classify_model_tier(&js_string_or_empty(model_name)),
                    "headroom": 100,
                    "isProviderPct": false,
                    "remainingLabel": "本地零云端消耗",
                }));
            }
        }
    }
    pool
}

/// `recommend_sub_agent_routing` with the custom peers passed in (no file access).
pub(crate) fn recommend_with_peers(state: &Value, difficulty: &str, custom_peers: &[Value]) -> Value {
    let balance_enabled = state.t("quotaBalanceEnabled");
    let pool = build_pool(state, custom_peers);
    let usable = usable_candidates(&pool);

    let pick = |tier: &str| -> Value {
        pick_best_for_tier(&pool, &usable, tier, balance_enabled)
            .map(|i| pool[i].clone())
            .unwrap_or(Value::Null)
    };
    let simple = pick("simple");
    let medium = pick("medium");
    let complex = pick("complex");

    let norm_diff = if difficulty == "simple" || difficulty == "complex" { difficulty } else { "medium" };
    let by_diff = match norm_diff {
        "simple" => &simple,
        "complex" => &complex,
        _ => &medium,
    };
    let recommended = if !by_diff.is_null() {
        by_diff.clone()
    } else if !medium.is_null() {
        medium.clone()
    } else {
        pool.first().cloned().unwrap_or(Value::Null)
    };

    json!({
        "balanceEnabled": balance_enabled,
        "difficulty": norm_diff,
        "recommended": recommended,
        "tiers": { "simple": simple, "medium": medium, "complex": complex },
        "pool": pool,
    })
}

/// JS default for `difficulty` was `"medium"`; pass `""` for the default.
pub fn recommend_sub_agent_routing(state: &Value, difficulty: &str) -> Value {
    recommend_with_peers(state, difficulty, &crate::bus::load_custom_peers())
}

pub fn compact_routing_for_mcp(state: &Value) -> Value {
    let r = recommend_sub_agent_routing(state, "");
    let or_null = |v: &Value| if truthy(v) { v.clone() } else { Value::Null };
    json!({
        "bal": r.at("balanceEnabled"),
        "simple": or_null(r.at("tiers").at("simple").at("model")),
        "medium": or_null(r.at("tiers").at("medium").at("model")),
        "complex": or_null(r.at("tiers").at("complex").at("model")),
        "pick": or_null(r.at("recommended").at("model")),
        "peer": or_null(r.at("recommended").at("peer")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(state: &Value, difficulty: &str) -> Value {
        recommend_with_peers(state, difficulty, &[])
    }

    /// The quota rows observed on the live board when the bad recommendation was made.
    fn live_state(balance: bool) -> Value {
        json!({
            "quotaBalanceEnabled": balance,
            "modelQuotas": [
                { "model": "gpt-6.2-sol", "provider": "OpenAI Codex (实返)", "remainingPct": 100,
                  "quotaKind": "provider", "remainingLabel": "5h 余 100% · 7d 余 97%" },
                { "model": "gemini-4-neon-high", "provider": "Google Antigravity (实返)", "remainingPct": 5,
                  "quotaKind": "provider", "remainingLabel": "官方余 5% · 20h2m后重置" },
                { "model": "claude-fable-5-2", "provider": "Anthropic (实测用量 · 无官方%)", "remainingPct": null,
                  "quotaKind": "usage_only", "remainingLabel": "5h 已用 3.1M", "usageLastHourTokens": 761130 },
                { "model": "claude-opus-5-5", "provider": "Anthropic (实测用量 · 无官方%)", "remainingPct": null,
                  "quotaKind": "usage_only", "remainingLabel": "5h 已用 252K", "usageLastHourTokens": 0 }
            ]
        })
    }

    #[test]
    fn tiers_and_peers_match_js() {
        assert_eq!(classify_model_tier("claude-haiku-4"), "simple");
        assert_eq!(classify_model_tier("claude-opus-4"), "complex");
        assert_eq!(classify_model_tier("gpt-6.2-sol"), "complex");
        assert_eq!(classify_model_tier("o3"), "complex");
        assert_eq!(classify_model_tier("claude-sonnet-5-5"), "medium");
        assert_eq!(classify_model_tier("qwen2.5-coder:32b"), "medium");
        // "mini" must start a word: the JS pattern also hit the "mini" inside "gemini".
        assert_eq!(classify_model_tier("gemini-4-neon-high"), "medium");
        assert_eq!(classify_model_tier("gemini-2.5-pro"), "complex");
        assert_eq!(classify_model_tier("gemini-2.5-flash"), "simple");
        assert_eq!(classify_model_tier("gpt-5-mini"), "simple");
        assert_eq!(classify_model_tier("o4-mini"), "simple");
        assert_eq!(classify_model_tier(""), "medium");

        assert_eq!(infer_provider_peer("claude-fable-5-2", ""), "claude");
        assert_eq!(infer_provider_peer("gpt-6.2-sol", "OpenAI Codex"), "codex");
        assert_eq!(infer_provider_peer("gemini-4-neon-high", ""), "gemini");
        assert_eq!(infer_provider_peer("qwen2.5", ""), "local");
        assert_eq!(infer_provider_peer("qwen2.5", " Local "), "local");
        assert_eq!(infer_provider_peer("mistral-large", "Mistral"), "mistral");
    }

    #[test]
    fn headroom_matches_js() {
        assert_eq!(compute_quota_headroom(&Value::Null), json!(50));
        assert_eq!(compute_quota_headroom(&json!({ "remainingPct": 81.5 })), json!(82));
        assert_eq!(compute_quota_headroom(&json!({ "remainingPct": 140 })), json!(100));
        assert_eq!(compute_quota_headroom(&json!({ "remainingPct": -3 })), json!(0));
        assert_eq!(compute_quota_headroom(&json!({ "remainingLabel": "1.5M tok" })), json!(40));
        assert_eq!(compute_quota_headroom(&json!({ "remainingLabel": "500 k tok used" })), json!(80));
        assert_eq!(compute_quota_headroom(&json!({ "usageLastHourTokens": 761130 })), json!(70));
        assert_eq!(compute_quota_headroom(&json!({ "usageLastHourTokens": 9_000_000 })), json!(10));
        assert_eq!(compute_quota_headroom(&json!({})), json!(95));
        // The real Claude label has no "tok" suffix, so (as in JS) the hourly counter is used.
        assert_eq!(
            compute_quota_headroom(&json!({ "remainingPct": null, "remainingLabel": "5h 已用 3.1M", "usageLastHourTokens": 661981 })),
            json!(74)
        );
    }

    #[test]
    fn depleted_model_is_not_picked_when_others_have_headroom() {
        for balance in [false, true] {
            let state = live_state(balance);
            for difficulty in ["simple", "medium", "complex"] {
                let r = rec(&state, difficulty);
                assert_ne!(
                    r.at("recommended").s("model"),
                    "gemini-4-neon-high",
                    "balance={balance} difficulty={difficulty}"
                );
                for tier in ["simple", "medium", "complex"] {
                    assert_ne!(r.at("tiers").at(tier).s("model"), "gemini-4-neon-high");
                }
            }
            // The depleted row is still reported in the pool.
            let r = rec(&state, "medium");
            assert!(r.arr("pool").iter().any(|c| c.s("model") == "gemini-4-neon-high"));
        }
        // Balancing off: the candidate with the most headroom among the remaining tiers wins.
        let r = rec(&live_state(false), "simple");
        assert_eq!(r.at("recommended").s("model"), "gpt-6.2-sol");
        assert_eq!(r.s("difficulty"), "simple");
    }

    #[test]
    fn unknown_percentage_counts_as_headroom() {
        // Only alternative is a usage-only (null %) row that is itself heavily used.
        let state = json!({ "modelQuotas": [
            { "model": "gemini-4-flash", "provider": "Google", "remainingPct": 15 },
            { "model": "claude-fable-5-2", "provider": "Anthropic", "remainingPct": null, "usageLastHourTokens": 9_000_000 }
        ]});
        let r = rec(&state, "simple");
        assert_eq!(r.at("recommended").s("model"), "claude-fable-5-2");
        assert_eq!(r.at("recommended").at("headroom"), &json!(10));
        // 16% is above the floor: the exact tier match wins as before.
        let state = json!({ "modelQuotas": [
            { "model": "gemini-4-flash", "provider": "Google", "remainingPct": 16 },
            { "model": "claude-fable-5-2", "provider": "Anthropic", "remainingPct": null }
        ]});
        assert_eq!(rec(&state, "simple").at("recommended").s("model"), "gemini-4-flash");
    }

    #[test]
    fn all_depleted_falls_back_to_most_headroom() {
        let state = json!({ "modelQuotas": [
            { "model": "claude-haiku-4", "provider": "Anthropic", "remainingPct": 5 },
            { "model": "gpt-6.2-sol", "provider": "OpenAI", "remainingPct": 12 }
        ]});
        assert_eq!(rec(&state, "simple").at("recommended").s("model"), "gpt-6.2-sol");
        let state = json!({ "modelQuotas": [ { "model": "claude-haiku-4", "remainingPct": 3 } ] });
        assert_eq!(rec(&state, "complex").at("recommended").s("model"), "claude-haiku-4");
    }

    #[test]
    fn healthy_pool_behaves_like_js() {
        // Expected values produced by the JS implementation for the same state.
        let state = json!({ "quotaBalanceEnabled": false, "modelQuotas": [
            { "model": "claude-opus-4-6", "provider": "Anthropic", "remainingPct": 68, "remainingLabel": "a" },
            { "model": "claude-sonnet-4-5", "provider": "Anthropic", "remainingPct": 81 },
            { "model": "claude-haiku-4-5", "provider": "Anthropic", "remainingPct": 74 },
            { "model": "gpt-5-codex", "provider": "OpenAI", "remainingPct": 93 },
            { "model": "gemini-2.5-flash", "provider": "Google", "remainingPct": 96 }
        ]});
        let r = rec(&state, "");
        assert_eq!(r.s("difficulty"), "medium");
        assert_eq!(r.at("tiers").at("simple").s("model"), "gemini-2.5-flash");
        assert_eq!(r.at("tiers").at("medium").s("model"), "gpt-5-codex");
        assert_eq!(r.at("tiers").at("complex").s("model"), "claude-opus-4-6");
        assert_eq!(r.at("recommended").s("model"), "gpt-5-codex");
        let keys: Vec<&str> = r.as_object().map(|m| m.keys().map(String::as_str).collect()).unwrap_or_default();
        assert_eq!(keys, ["balanceEnabled", "difficulty", "recommended", "tiers", "pool"]);
        let cand_keys: Vec<&str> =
            r.arr("pool")[0].as_object().map(|m| m.keys().map(String::as_str).collect()).unwrap_or_default();
        assert_eq!(cand_keys, ["model", "provider", "peer", "tier", "headroom", "isProviderPct", "remainingLabel"]);

        let mut balanced = state.clone();
        balanced.set("quotaBalanceEnabled", true);
        let r = rec(&balanced, "complex");
        assert_eq!(r.at("balanceEnabled"), &json!(true));
        assert_eq!(r.at("tiers").at("simple").s("model"), "gemini-2.5-flash");
        assert_eq!(r.at("tiers").at("medium").s("model"), "gemini-2.5-flash");
        assert_eq!(r.at("tiers").at("complex").s("model"), "gpt-5-codex");
        assert_eq!(r.at("recommended").s("model"), "gpt-5-codex");
    }

    #[test]
    fn empty_state_and_custom_peers() {
        let r = rec(&json!({}), "medium");
        assert!(r.at("recommended").is_null());
        assert!(r.at("tiers").at("simple").is_null());
        assert_eq!(r.arr("pool").len(), 0);

        let peers = vec![
            json!({ "name": "local-qwen", "type": "ollama", "model": "qwen2.5-coder:32b" }),
            json!({ "name": "my-cli", "type": "cli", "command": "foo" }),
        ];
        let r = recommend_with_peers(&json!({ "quotaBalanceEnabled": true }), "simple", &peers);
        assert_eq!(r.arr("pool").len(), 1);
        assert_eq!(r.at("recommended").s("model"), "qwen2.5-coder:32b");
        assert_eq!(r.at("recommended").s("peer"), "local-qwen");
        assert_eq!(r.at("recommended").s("provider"), "Local");
        assert_eq!(r.at("recommended").at("headroom"), &json!(100));
    }

    #[test]
    fn merged_claude_row_is_tolerated() {
        let merged = json!({ "quotaBalanceEnabled": false, "modelQuotas": [
            { "model": "gemini-4-neon-high", "provider": "Google Antigravity (实返)", "remainingPct": 5 },
            { "model": "claude-fable-5-2", "provider": "Anthropic (实测用量 · 无官方%)", "remainingPct": null,
              "remainingLabel": "5h 已用 5.7M", "usageLastHourTokens": 500000,
              "mergedModels": [
                  { "model": "claude-fable-5-2", "tokens5h": 3100000 },
                  { "model": "claude-sonnet-5-5", "tokens5h": 2400000 },
                  { "model": "claude-haiku-5", "tokens5h": 1000 },
                  { "tokens5h": 5 },
                  null
              ] }
        ]});
        let r = rec(&merged, "medium");
        let models: Vec<&str> = r.arr("pool").iter().map(|c| c.s("model")).collect();
        assert_eq!(models, ["gemini-4-neon-high", "claude-fable-5-2", "claude-sonnet-5-5", "claude-haiku-5"]);
        // Every model of the merged row shares the row's headroom.
        assert!(r.arr("pool")[1..].iter().all(|c| c.at("headroom") == &json!(80) && c.s("peer") == "claude"));
        assert_eq!(r.at("tiers").at("simple").s("model"), "claude-haiku-5");
        assert_eq!(r.at("tiers").at("medium").s("model"), "claude-sonnet-5-5");
        assert_eq!(r.at("tiers").at("complex").s("model"), "claude-fable-5-2");

        // A legacy row and an empty mergedModels array give exactly one candidate.
        let legacy = json!({ "modelQuotas": [
            { "model": "claude-fable-5-2", "provider": "Anthropic", "remainingPct": null, "mergedModels": [] }
        ]});
        assert_eq!(rec(&legacy, "medium").arr("pool").len(), 1);
        // Odd shapes never panic.
        let odd = json!({ "modelQuotas": [ null, 3, "x", { "mergedModels": "nope" }, { "model": 7, "mergedModels": [1, {}] } ] });
        assert_eq!(rec(&odd, "medium").arr("pool").len(), 5);
    }
}
