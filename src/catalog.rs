//! The catalog: engine metadata + live status, merged into one serializable
//! view. Shared by `switchchat status --json` (1.4) and `GET /api/engines` (2.2).

use serde::Serialize;

use crate::config::Config;
use crate::engine::{ModelInfo, probe_all};

/// One engine in the catalog: config metadata merged with its live status.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct EngineCatalog {
    pub name: String,
    pub short: String,
    pub host: String,
    pub port: u16,
    pub up: bool,
    pub local: bool,
    pub models: Vec<ModelInfo>,
}

/// The whole catalog — what `status --json` and `GET /api/engines` emit.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Catalog {
    pub engines: Vec<EngineCatalog>,
}

impl Catalog {
    /// Probe every engine and merge the result with its config metadata.
    pub fn build(cfg: &Config) -> Catalog {
        let statuses = probe_all(cfg);
        let engines = cfg
            .engines
            .iter()
            .zip(statuses)
            .map(|(engine, status)| EngineCatalog {
                name: engine.name.clone(),
                short: engine.short.clone(),
                host: engine.host.clone(),
                port: engine.port,
                up: status.up,
                local: engine.is_local(),
                models: status.models,
            })
            .collect();
        Catalog { engines }
    }

    /// Pretty-printed JSON (the design.md §5.1 shape).
    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Engine, ModelSource};
    use crate::mock::{MockConfig, MockEngine};
    use serde_json::json;

    #[test]
    fn builds_and_serializes() {
        let mock = MockEngine::start(MockConfig {
            models: vec![
                json!({ "id": "loaded-model", "status": { "value": "loaded" } }),
                json!({ "id": "cold-model", "status": { "value": "unloaded" } }),
            ],
            ..Default::default()
        });
        let cfg = Config {
            listen: "127.0.0.1".into(),
            port: 8083,
            token_file: None,
            api_key_file: None,
            tools: None,
            engines: vec![Engine {
                name: "MOCK".into(),
                short: "MOCK".into(),
                host: "127.0.0.1".into(),
                port: mock.port(),
                models: ModelSource::Api("api".into()),
                service: Default::default(),
                state: None,
                log: None,
                post_swap: vec![],
                tools: None,
            }],
        };

        let catalog = Catalog::build(&cfg);
        assert_eq!(catalog.engines.len(), 1);
        let e = &catalog.engines[0];
        assert_eq!(e.name, "MOCK");
        assert!(e.up);
        assert!(e.local);
        assert_eq!(e.models.len(), 2);

        // the JSON shape (design.md §5.1): state as a lowercase string, and an
        // api-discovered model carries no registry_key
        let v: serde_json::Value = serde_json::from_str(&catalog.to_json()).unwrap();
        assert_eq!(v["engines"][0]["name"], "MOCK");
        assert_eq!(v["engines"][0]["up"], true);
        assert_eq!(v["engines"][0]["local"], true);
        assert_eq!(v["engines"][0]["models"][0]["state"], "loaded");
        assert_eq!(v["engines"][0]["models"][1]["state"], "cold");
        assert!(v["engines"][0]["models"][0].get("registry_key").is_none());
    }
}
