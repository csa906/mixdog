//! The keyless web-search setting (`agent.keylessSearch`): pure functions over its JSON, shared by the config that stores
//! it and the search that reads it.

use serde_json::Value;
use serde_json::json;

/// The engines, in their default order. All but the ones in [`KEYLESS_KEY_REQUIRED`] answer without a key.
pub const KEYLESS_ENGINE_IDS: [&str; 6] = ["parallel", "keenable", "exa", "duckduckgo", "firecrawl", "tavily"];

/// The engines an API key can be saved for.
pub const KEYLESS_KEY_ENGINE_IDS: [&str; 5] = ["parallel", "keenable", "exa", "firecrawl", "tavily"];

/// The engines that are skipped while no key is saved for them.
pub const KEYLESS_KEY_REQUIRED: [&str; 1] = ["tavily"];

/// The secret-store account of an engine's saved API key.
pub fn keyless_search_key_account(engine: &str) -> String {
    format!("keylessSearch.{engine}.apiKey")
}

/// The setting as it is answered: each engine of the normalized setting with `keySaved`, true for an engine in `saved`.
pub fn keyless_search_answer(normalized: &Value, saved: &[&str]) -> Value {
    let mut answer = normalized.clone();
    for entry in answer.get_mut("engines").and_then(Value::as_array_mut).into_iter().flatten() {
        let key_saved = entry.get("id").and_then(Value::as_str).is_some_and(|id| saved.contains(&id) && KEYLESS_KEY_ENGINE_IDS.contains(&id));
        if let Some(entry) = entry.as_object_mut() {
            entry.insert("keySaved".into(), Value::Bool(key_saved));
        }
    }
    answer
}

pub const KEYLESS_MODE_FALLBACK: &str = "fallback";
pub const KEYLESS_MODE_FIRST: &str = "first";

/// The setting in full: `{enabled, mode, engines: [{id, enabled}]}`. An absent or malformed part takes its default (on,
/// `fallback`, every engine on); `engines` keeps the stored order of known ids, each once, then the rest in default order.
pub fn normalize_keyless_search_config(value: Option<&Value>) -> Value {
    let stored = value.and_then(Value::as_object);
    let enabled = stored.and_then(|map| map.get("enabled")).and_then(Value::as_bool).unwrap_or(true);
    let mode = match stored.and_then(|map| map.get("mode")).and_then(Value::as_str) {
        Some(KEYLESS_MODE_FIRST) => KEYLESS_MODE_FIRST,
        _ => KEYLESS_MODE_FALLBACK,
    };
    let mut engines: Vec<(&str, bool)> = Vec::new();
    for entry in stored.and_then(|map| map.get("engines")).and_then(Value::as_array).into_iter().flatten() {
        let Some(id) = entry.get("id").and_then(Value::as_str).and_then(|id| KEYLESS_ENGINE_IDS.into_iter().find(|known| *known == id)) else {
            continue;
        };
        if engines.iter().all(|(seen, _)| *seen != id) {
            engines.push((id, entry.get("enabled").and_then(Value::as_bool).unwrap_or(true)));
        }
    }
    for id in KEYLESS_ENGINE_IDS {
        if engines.iter().all(|(seen, _)| *seen != id) {
            engines.push((id, true));
        }
    }
    json!({
        "enabled": enabled,
        "mode": mode,
        "engines": engines.into_iter().map(|(id, enabled)| json!({"id": id, "enabled": enabled})).collect::<Vec<_>>(),
    })
}

/// The engines a search may call, in order: none when the setting is off.
pub fn keyless_engine_order(normalized: &Value) -> Vec<&'static str> {
    if normalized.get("enabled") != Some(&Value::Bool(true)) {
        return Vec::new();
    }
    normalized
        .get("engines")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|entry| entry.get("enabled") == Some(&Value::Bool(true)))
        .filter_map(|entry| entry.get("id").and_then(Value::as_str))
        .filter_map(|id| KEYLESS_ENGINE_IDS.into_iter().find(|known| *known == id))
        .collect()
}

/// Whether the keyless engines run before the model's own search.
pub fn keyless_runs_first(normalized: &Value) -> bool {
    normalized.get("mode").and_then(Value::as_str) == Some(KEYLESS_MODE_FIRST)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unset_setting_is_on_as_a_fallback_with_every_engine() {
        let normalized = normalize_keyless_search_config(None);
        assert_eq!(normalized["enabled"], json!(true));
        assert!(!keyless_runs_first(&normalized));
        assert_eq!(keyless_engine_order(&normalized), ["parallel", "keenable", "exa", "duckduckgo", "firecrawl", "tavily"]);
    }

    #[test]
    fn a_stored_key_saved_flag_is_dropped_and_the_answer_tells_only_the_saved_keys() {
        let stored = json!({"engines": [{"id": "exa", "enabled": true, "keySaved": true}, {"id": "duckduckgo", "keySaved": true}]});
        let normalized = normalize_keyless_search_config(Some(&stored));
        assert!(normalized["engines"].as_array().unwrap().iter().all(|entry| entry.get("keySaved").is_none()), "{normalized}");
        let answer = keyless_search_answer(&normalized, &["tavily", "duckduckgo"]);
        let saved: Vec<(&str, bool)> =
            answer["engines"].as_array().unwrap().iter().map(|entry| (entry["id"].as_str().unwrap(), entry["keySaved"].as_bool().unwrap())).collect();
        assert_eq!(saved, [("exa", false), ("duckduckgo", false), ("parallel", false), ("keenable", false), ("firecrawl", false), ("tavily", true)]);
        assert_eq!(keyless_search_key_account("tavily"), "keylessSearch.tavily.apiKey");
    }

    #[test]
    fn the_stored_order_and_switches_decide_which_engines_run() {
        let stored = json!({
            "mode": "first",
            "engines": [
                {"id": "exa", "enabled": true},
                {"id": "unknown", "enabled": true},
                {"id": "parallel", "enabled": false},
                {"id": "exa", "enabled": false},
            ],
        });
        let normalized = normalize_keyless_search_config(Some(&stored));
        assert!(keyless_runs_first(&normalized));
        assert_eq!(keyless_engine_order(&normalized), ["exa", "keenable", "duckduckgo", "firecrawl", "tavily"]);
        assert_eq!(normalized["engines"].as_array().map(Vec::len), Some(6));
    }

    #[test]
    fn a_setting_switched_off_runs_no_engine() {
        let normalized = normalize_keyless_search_config(Some(&json!({"enabled": false})));
        assert!(keyless_engine_order(&normalized).is_empty());
    }
}
