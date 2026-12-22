//! Configuration: `engines.json`, the API key file, and the shared token.
//!
//! `engines.json` is the source of truth for engines (design.md §3). Path
//! resolution: `--config` > `$SWITCHCHAT_CONFIG` > `./engines.json` >
//! `~/.config/switchchat/engines.json`.

use std::path::{Path, PathBuf};

/// A model source per engine: discovered live from the API, or registry-driven.
#[derive(Debug, Clone, PartialEq, serde::Deserialize)]
#[serde(untagged)]
pub enum ModelSource {
    /// `"models": "api"` — discover from `GET /v1/models`.
    Api(String),
    /// `"models": { "file": …, "current_key_file": … }` — registry-driven (Splash).
    Registry {
        file: String,
        #[serde(default)]
        current_key_file: Option<String>,
    },
}

/// The init-system labels for the Controller seam (design.md §2.3).
#[derive(Debug, Clone, Default, PartialEq, serde::Deserialize)]
pub struct Service {
    #[serde(default)]
    pub launchd: Option<String>,
    #[serde(default)]
    pub systemd: Option<String>,
}

/// One inference engine.
#[derive(Debug, Clone, PartialEq, serde::Deserialize)]
pub struct Engine {
    pub name: String,
    pub short: String,
    pub host: String,
    pub port: u16,
    pub models: ModelSource,
    #[serde(default)]
    pub service: Service,
    #[serde(default)]
    pub exclusive: bool,
    #[serde(default)]
    pub log: Option<String>,
    #[serde(default)]
    pub post_swap: Vec<String>,
}

impl Engine {
    /// `http://host:port` — the engine's OpenAI-compatible base URL.
    pub fn base_url(&self) -> String {
        format!("http://{}:{}", self.host, self.port)
    }

    /// True when the engine runs on this machine (controls enabled) vs remote
    /// (chat + status only). design.md §3.
    pub fn is_local(&self) -> bool {
        matches!(self.host.as_str(), "localhost" | "127.0.0.1" | "::1")
    }
}

/// The top-level config.
#[derive(Debug, Clone, PartialEq, serde::Deserialize)]
pub struct Config {
    #[serde(default = "default_listen")]
    pub listen: String,
    #[serde(default = "default_port")]
    pub port: u16,
    #[serde(default)]
    pub token_file: Option<String>,
    #[serde(default)]
    pub api_key_file: Option<String>,
    pub engines: Vec<Engine>,
}

fn default_listen() -> String {
    "0.0.0.0".into()
}
fn default_port() -> u16 {
    8083
}

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// Expand a leading `~` to `$HOME`.
pub fn expand_tilde(p: &str) -> PathBuf {
    if p == "~" {
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home);
        }
    } else if let Some(rest) = p.strip_prefix("~/") {
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home).join(rest);
        }
    }
    PathBuf::from(p)
}

impl Config {
    /// Resolve the config path: explicit > `$SWITCHCHAT_CONFIG` > `./engines.json`
    /// > `~/.config/switchchat/engines.json`.
    pub fn resolve_path(explicit: Option<&Path>) -> PathBuf {
        if let Some(p) = explicit {
            return p.to_path_buf();
        }
        if let Ok(p) = std::env::var("SWITCHCHAT_CONFIG") {
            return expand_tilde(&p);
        }
        let cwd = PathBuf::from("engines.json");
        if cwd.exists() {
            return cwd;
        }
        expand_tilde("~/.config/switchchat/engines.json")
    }

    /// Parse a config from a JSON file.
    pub fn from_path(path: &Path) -> Result<Config> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let cfg: Config =
            serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(cfg)
    }

    /// Resolve + parse.
    pub fn load(explicit: Option<&Path>) -> Result<Config> {
        Config::from_path(&Config::resolve_path(explicit))
    }

    /// The shared engine API key — the first line of `api_key_file`.
    pub fn api_key(&self) -> Result<Option<String>> {
        match &self.api_key_file {
            None => Ok(None),
            Some(f) => {
                let path = expand_tilde(f);
                let text = std::fs::read_to_string(&path)
                    .map_err(|e| format!("{}: {e}", path.display()))?;
                Ok(text
                    .lines()
                    .next()
                    .map(|l| l.trim().to_string())
                    .filter(|s| !s.is_empty()))
            }
        }
    }

    /// The shared LAN token — the trimmed contents of `token_file`.
    pub fn token(&self) -> Result<Option<String>> {
        match &self.token_file {
            None => Ok(None),
            Some(f) => {
                let path = expand_tilde(f);
                let text = std::fs::read_to_string(&path)
                    .map_err(|e| format!("{}: {e}", path.display()))?;
                Ok(Some(text.trim().to_string()))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn real_config() -> Config {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("engines.json");
        Config::from_path(&path).expect("engines.json parses")
    }

    fn by_name(cfg: &Config) -> HashMap<&str, &Engine> {
        cfg.engines.iter().map(|e| (e.name.as_str(), e)).collect()
    }

    #[test]
    fn parses_the_four_engines() {
        let cfg = real_config();
        assert_eq!(cfg.engines.len(), 4);
        let names: Vec<&str> = cfg.engines.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["LLAMA.CPP", "LLAMA.PREPROD", "OMLX", "SPLASH"]);
    }

    #[test]
    fn ports_hosts_services() {
        let cfg = real_config();
        let e = by_name(&cfg);

        let llama = e["LLAMA.CPP"];
        assert_eq!(llama.port, 8080);
        assert_eq!(llama.host, "localhost");
        assert_eq!(llama.base_url(), "http://localhost:8080");
        assert_eq!(
            llama.service.launchd.as_deref(),
            Some("com.local.llama-server")
        );
        assert!(llama.exclusive);
        assert!(llama.is_local());

        let splash = e["SPLASH"];
        assert_eq!(splash.port, 8082);
        assert_eq!(
            splash.service.launchd.as_deref(),
            Some("com.local.splash-server")
        );
        assert!(!splash.exclusive);
    }

    #[test]
    fn model_sources() {
        let cfg = real_config();
        let e = by_name(&cfg);

        assert!(matches!(e["LLAMA.CPP"].models, ModelSource::Api(_)));
        match &e["SPLASH"].models {
            ModelSource::Registry {
                file,
                current_key_file,
            } => {
                assert_eq!(file, "~/ai/scripts/splash-models.json");
                assert_eq!(
                    current_key_file.as_deref(),
                    Some("~/.config/llama/splash-model")
                );
            }
            other => panic!("expected Registry, got {other:?}"),
        }
    }

    #[test]
    fn tilde_expansion() {
        let home = std::env::var("HOME").unwrap();
        assert_eq!(
            expand_tilde("~/foo/bar"),
            PathBuf::from(&home).join("foo/bar")
        );
        assert_eq!(expand_tilde("~"), PathBuf::from(&home));
        assert_eq!(expand_tilde("/abs/path"), PathBuf::from("/abs/path"));
    }

    #[test]
    fn resolve_path_explicit_wins() {
        assert_eq!(
            Config::resolve_path(Some(Path::new("/tmp/x/engines.json"))),
            PathBuf::from("/tmp/x/engines.json")
        );
    }

    #[test]
    fn api_key_reads_first_line() {
        let kf = std::env::temp_dir().join("switchchat-test-api-keys");
        std::fs::write(&kf, "sk-first-line\nsk-second-line\n").unwrap();
        let cfg = Config {
            listen: "0.0.0.0".into(),
            port: 8083,
            token_file: None,
            api_key_file: Some(kf.display().to_string()),
            engines: vec![],
        };
        assert_eq!(cfg.api_key().unwrap().as_deref(), Some("sk-first-line"));
        std::fs::remove_file(&kf).ok();
    }
}
