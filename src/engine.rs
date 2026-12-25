//! Engine reachability + model-state resolution (design.md §4.2).
//!
//! `probe` hits an engine's `/v1/models` and resolves each model's state:
//!
//! - **Api** sources (llama.cpp router, oMLX) — the router's entries carry a
//!   `status.value`; `loaded` → `Loaded`, everything else → `Cold`. oMLX carries
//!   no status, so its models resolve to `Cold` until the admin endpoint refines
//!   them (open question — confirmed when `status` probes live in 1.4).
//! - **Registry** sources (Splash) — the model list comes from the registry file;
//!   the served key (key file, else registry default) is `Served`, the rest are
//!   `Registry` (swap candidates). The registry is on disk, so its models are
//!   listed even when the engine is down.
//!
//! The state resolvers are **pure functions over JSON** so they're unit-tested
//! against canned fixtures; the HTTP wrapper (`fetch_models`) is exercised by the
//! mock engine in 1.3.

use std::time::Duration;

use serde_json::Value;

use crate::config::{Config, Engine, ModelSource, expand_tilde};

/// A model's load state (design.md §4.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ModelState {
    /// Splash's currently-served model.
    Served,
    /// Router model resident (`status.value == "loaded"`).
    Loaded,
    /// oMLX model in the LRU cache.
    Resident,
    /// Listed but not loaded — sending triggers an on-demand load.
    Cold,
    /// Splash registry entry not currently served — a swap candidate.
    Registry,
}

impl ModelState {
    /// The "green" states (served / loaded / resident); `false` for grey
    /// (cold / registry). design.md §4.1.
    pub fn active(&self) -> bool {
        matches!(
            self,
            ModelState::Served | ModelState::Loaded | ModelState::Resident
        )
    }
}

/// One model + its resolved state.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct ModelInfo {
    pub id: String,
    pub state: ModelState,
    /// For Splash registry entries: the registry key to swap to (design.md
    /// §5.1). `None` for api-discovered models.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub registry_key: Option<String>,
}

/// One engine's live status.
#[derive(Debug, Clone, PartialEq)]
pub struct EngineStatus {
    pub up: bool,
    pub models: Vec<ModelInfo>,
}

// ------------------------------------------------------------- state resolvers ----
// Pure functions over JSON — the unit-testable core.

/// Resolve states from a `GET /v1/models` body (router / oMLX).
///
/// Router entries carry `status.value` (`loaded` → `Loaded`, else `Cold`);
/// oMLX entries carry no status → `Cold`.
pub fn states_from_api_models(body: &Value) -> Vec<ModelInfo> {
    body.get("data")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|m| {
                    let id = m.get("id")?.as_str()?.to_string();
                    let state = match m.pointer("/status/value").and_then(Value::as_str) {
                        Some("loaded") => ModelState::Loaded,
                        _ => ModelState::Cold,
                    };
                    Some(ModelInfo {
                        id,
                        state,
                        registry_key: None,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Overlay an engine's `GET /v1/models/status` report (oMLX shape: a
/// `models` array with `loaded` / `is_loading` booleans) onto API-discovered
/// states. Only `Cold` entries are ever upgraded — an engine that already
/// reports richer states (the router's `status.value`, Splash's served) keeps
/// them. Loaded — or actively loading — entries become `Resident` (design
/// §4.2: oMLX's LRU-cache state). Closes the oMLX open question: the admin
/// endpoint lives in the public `/v1/` namespace.
pub fn overlay_api_status(mut models: Vec<ModelInfo>, status: &Value) -> Vec<ModelInfo> {
    let Some(entries) = status.get("models").and_then(Value::as_array) else {
        return models;
    };
    for m in &mut models {
        if m.state != ModelState::Cold {
            continue;
        }
        let resident = entries.iter().any(|e| {
            e.get("id").and_then(Value::as_str) == Some(m.id.as_str())
                && (e.get("loaded").and_then(Value::as_bool).unwrap_or(false)
                    || e.get("is_loading")
                        .and_then(Value::as_bool)
                        .unwrap_or(false))
        });
        if resident {
            m.state = ModelState::Resident;
        }
    }
    models
}

/// Resolve states from a Splash registry: the current key is `Served`, the rest
/// are `Registry` (swap candidates). design.md §4.2 / §4.3.
pub fn states_from_registry(registry: &Value, current: &str) -> Vec<ModelInfo> {
    registry
        .get("models")
        .and_then(Value::as_object)
        .map(|models| {
            models
                .iter()
                .map(|(key, entry)| {
                    let id = entry
                        .get("served_name")
                        .and_then(Value::as_str)
                        .or_else(|| entry.get("model").and_then(Value::as_str))
                        .unwrap_or(key.as_str())
                        .to_string();
                    let state = if key.as_str() == current {
                        ModelState::Served
                    } else {
                        ModelState::Registry
                    };
                    ModelInfo {
                        id,
                        state,
                        registry_key: Some(key.to_string()),
                    }
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The served Splash key: the key file's value if it names a registered model,
/// else the registry default. (Mirrors the TUI's resolution.)
pub fn resolve_current_key(current_key_file: &Option<String>, registry: &Value) -> String {
    let default = registry
        .get("default")
        .and_then(Value::as_str)
        .unwrap_or("");
    if let Some(f) = current_key_file {
        if let Ok(k) = std::fs::read_to_string(expand_tilde(f)) {
            let k = k.trim();
            if registry.get("models").and_then(|m| m.get(k)).is_some() {
                return k.to_string();
            }
        }
    }
    default.to_string()
}

// ------------------------------------------------------------------------- probe ----

/// Probe one engine: reachability + resolved model states.
pub fn probe(engine: &Engine, key: Option<&str>) -> EngineStatus {
    let (up, body) = fetch_models(engine, key);
    let models = match &engine.models {
        ModelSource::Api(_) => {
            let mut models = body
                .as_ref()
                .map(states_from_api_models)
                .unwrap_or_default();
            // Engines that report load state (oMLX's /v1/models/status)
            // refine the cold guesses. Absent endpoint → no-op. Skipped
            // when the engine is down — no second timeout per dead engine.
            if up {
                if let Some(status) = fetch_model_status(engine, key) {
                    models = overlay_api_status(models, &status);
                }
            }
            models
        }
        ModelSource::Registry {
            file,
            current_key_file,
        } => read_registry(file)
            .map(|reg| {
                let current = resolve_current_key(current_key_file, &reg);
                states_from_registry(&reg, &current)
            })
            .unwrap_or_default(),
    };
    EngineStatus { up, models }
}

/// Probe every engine (index-aligned with `cfg.engines`).
pub fn probe_all(cfg: &Config) -> Vec<EngineStatus> {
    let key = cfg.api_key().ok().flatten();
    cfg.engines
        .iter()
        .map(|e| probe(e, key.as_deref()))
        .collect()
}

/// `GET /v1/models` → `(up, body)`. `up` is true whenever the engine *responded*
/// (even non-200); `body` is the parsed JSON when 200. A transport failure
/// (refused / timeout / DNS) → `(false, None)`.
fn fetch_models(engine: &Engine, key: Option<&str>) -> (bool, Option<Value>) {
    call_json(engine, key, "/v1/models").unwrap_or((false, None))
}

/// `GET /v1/models/status` — the load-state report, oMLX's shape by default;
/// `state.status_path` overrides the path (design.md §4.2). `None` when the
/// engine doesn't expose it (404), is down, or answers with junk.
fn fetch_model_status(engine: &Engine, key: Option<&str>) -> Option<Value> {
    let path = engine
        .state
        .as_ref()
        .map(|s| s.status_path.as_str())
        .unwrap_or("/v1/models/status");
    let (up, body) = call_json(engine, key, path)?;
    if up { body } else { None }
}

fn call_json(engine: &Engine, key: Option<&str>, path: &str) -> Option<(bool, Option<Value>)> {
    let url = format!("{}{path}", engine.base_url());
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(2))
        .timeout_read(Duration::from_secs(3))
        .build();
    let req = match key {
        Some(k) => agent.get(&url).set("Authorization", &format!("Bearer {k}")),
        None => agent.get(&url),
    };
    match req.call() {
        Ok(resp) => {
            let body = if resp.status() == 200 {
                resp.into_string()
                    .ok()
                    .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            } else {
                None
            };
            Some((true, body))
        }
        // responded with status >= 400 (e.g. 401) — up, but no body
        Err(ureq::Error::Status(_, _)) => Some((true, None)),
        // transport failure — down
        Err(_) => None,
    }
}

/// Read + parse a Splash registry file.
fn read_registry(file: &str) -> Option<Value> {
    let text = std::fs::read_to_string(expand_tilde(file)).ok()?;
    serde_json::from_str(&text).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn router_status_value() {
        let body = json!({
            "data": [
                { "id": "loaded-model", "status": { "value": "loaded" } },
                { "id": "unloaded-model", "status": { "value": "unloaded" } },
                { "id": "loading-model", "status": { "value": "loading" } }
            ]
        });
        let models = states_from_api_models(&body);
        assert_eq!(models.len(), 3);
        assert_eq!(
            models[0],
            ModelInfo {
                id: "loaded-model".into(),
                state: ModelState::Loaded,
                registry_key: None
            }
        );
        assert_eq!(models[1].state, ModelState::Cold); // unloaded → Cold
        assert_eq!(models[2].state, ModelState::Cold); // loading → Cold (transient)
    }

    #[test]
    fn omlx_without_status_is_cold() {
        let body = json!({ "data": [ { "id": "mlx-model" } ] });
        let models = states_from_api_models(&body);
        assert_eq!(models.len(), 1);
        // no status.value → Cold; the /v1/models/status overlay refines it
        assert_eq!(models[0].state, ModelState::Cold);
    }

    #[test]
    fn status_overlay_upgrades_cold_only() {
        let body = json!({
            "data": [
                { "id": "a" },
                { "id": "b" },
                { "id": "c", "status": { "value": "loaded" } },
                { "id": "d" }
            ]
        });
        let models = states_from_api_models(&body);
        let status = json!({
            "loaded_count": 2,
            "models": [
                { "id": "a", "loaded": true, "is_loading": false },
                { "id": "b", "loaded": false, "is_loading": true },
                { "id": "c", "loaded": true, "is_loading": false },
                { "id": "absent-in-status" }
            ]
        });
        let out = overlay_api_status(models, &status);
        assert_eq!(out[0].state, ModelState::Resident); // loaded
        assert_eq!(out[1].state, ModelState::Resident); // is_loading counts
        assert_eq!(out[2].state, ModelState::Loaded); // richer state kept
        assert_eq!(out[3].state, ModelState::Cold); // not in the report

        // junk / absent shapes are no-ops
        assert_eq!(overlay_api_status(vec![], &status).len(), 0);
        let one = states_from_api_models(&json!({"data":[{"id":"a"}]}));
        assert_eq!(
            overlay_api_status(one, &json!({}))[0].state,
            ModelState::Cold
        );
    }

    /// Wire test: a mock engine that serves /v1/models/status refines its
    /// catalog through the real probe path (key injected, JSON parsed).
    #[test]
    fn probe_applies_the_status_overlay() {
        use crate::config::{Engine, ModelSource, Service};
        use crate::mock::{MockConfig, MockEngine};

        let mock = MockEngine::start(MockConfig {
            models: vec![json!({"id": "mlx-model"})],
            model_status: Some(json!({
                "models": [{ "id": "mlx-model", "loaded": true, "is_loading": false }]
            })),
            ..Default::default()
        });
        let addr = mock.base_url().trim_start_matches("http://").to_string();
        let (host, port) = addr.split_once(':').unwrap();
        let engine = Engine {
            name: "OMLX".into(),
            short: "o".into(),
            host: host.into(),
            port: port.parse().unwrap(),
            models: ModelSource::Api("/v1/models".into()),
            service: Service::default(),
            state: None,
            log: None,
            post_swap: vec![],
            tools: None,
        };
        let status = crate::engine::probe(&engine, Some("test-key"));
        assert!(status.up);
        assert_eq!(status.models.len(), 1);
        assert_eq!(status.models[0].state, ModelState::Resident);
    }

    #[test]
    fn registry_served_vs_candidates() {
        let reg = json!({
            "default": "qwen4",
            "models": {
                "qwen4":   { "served_name": "AtomicChat-Qwen4" },
                "glimmer": { "served_name": "Muse-Glimmer" },
                "inkling": { "model": "local/inkling" }
            }
        });
        let models = states_from_registry(&reg, "qwen4");
        assert_eq!(models.len(), 3);

        let served = models
            .iter()
            .find(|m| m.state == ModelState::Served)
            .unwrap();
        assert_eq!(served.id, "AtomicChat-Qwen4");
        assert_eq!(served.registry_key.as_deref(), Some("qwen4"));

        // inkling has no served_name → falls back to its model id
        let inkling = models.iter().find(|m| m.id == "local/inkling").unwrap();
        assert_eq!(inkling.state, ModelState::Registry);
        assert_eq!(inkling.registry_key.as_deref(), Some("inkling"));
        assert_eq!(
            models
                .iter()
                .filter(|m| m.state == ModelState::Registry)
                .count(),
            2
        );
    }

    #[test]
    fn resolve_current_key_file_then_default() {
        let reg = json!({ "default": "qwen4", "models": { "qwen4": {}, "glimmer": {} } });

        // no key file → registry default
        assert_eq!(resolve_current_key(&None, &reg), "qwen4");

        let dir = std::env::temp_dir().join("switchchat-test-curkey");
        std::fs::create_dir_all(&dir).unwrap();
        let kf = dir.join("splash-model");

        // key file naming a registered model → that key
        std::fs::write(&kf, "glimmer\n").unwrap();
        assert_eq!(
            resolve_current_key(&Some(kf.display().to_string()), &reg),
            "glimmer"
        );

        // key file naming an unknown model → default
        std::fs::write(&kf, "not-registered\n").unwrap();
        assert_eq!(
            resolve_current_key(&Some(kf.display().to_string()), &reg),
            "qwen4"
        );

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn model_state_active_states() {
        assert!(ModelState::Served.active());
        assert!(ModelState::Loaded.active());
        assert!(ModelState::Resident.active());
        assert!(!ModelState::Cold.active());
        assert!(!ModelState::Registry.active());
    }

    /// Live sanity check (needs running engines): probe the configured engines
    /// and print their status. Resolves the config the normal way (machine
    /// config first, repo example last). Run with:
    /// `cargo test -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn live_probe() {
        let cfg = Config::load(None).expect("a resolvable engines.json");
        let statuses = probe_all(&cfg);
        for (engine, status) in cfg.engines.iter().zip(&statuses) {
            println!("{} :{}  up={}", engine.name, engine.port, status.up);
            for m in &status.models {
                println!("    {:<46} {:?}", m.id, m.state);
            }
        }
    }
}
