//! Configuration: `engines.json`, the API key file, and the shared token.
//!
//! `engines.json` is the source of truth for engines (design.md §3).
//! Precedence: `--config` > `$SWITCHCHAT_CONFIG` >
//! `~/.config/switchchat/engines.json` > `./engines.json`. The machine config
//! comes before the repo copy on purpose: engines are a property of the
//! machine, not of the checkout — a cloned repo's `engines.json` (the bundled
//! example) must never shadow the operator's `~/.config` one.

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

/// Per-engine tool plane (§4.10): `false` = no tools for this engine;
/// `{list, execute, args_key}` = custom plane paths (absent ⇒ auto-detect
/// the known llama.cpp / oMLX shapes).
#[derive(Debug, Clone, PartialEq, serde::Deserialize)]
#[serde(untagged)]
pub enum EngineTools {
    Off(bool),
    Plane {
        #[serde(default)]
        list: Option<String>,
        #[serde(default)]
        execute: Option<String>,
        #[serde(default)]
        args_key: Option<String>,
    },
}

impl EngineTools {
    pub fn is_off(&self) -> bool {
        matches!(self, EngineTools::Off(false))
    }
}

/// Global tools config (§4.10 tier 3 — the builtin executor).
#[derive(Debug, Clone, Default, PartialEq, serde::Deserialize)]
pub struct ToolsConfig {
    #[serde(default)]
    pub builtin: Option<BuiltinTools>,
}

#[derive(Debug, Clone, Default, PartialEq, serde::Deserialize)]
pub struct BuiltinTools {
    #[serde(default)]
    pub search: Option<SearchTools>,
    #[serde(default)]
    pub fetch: Option<FetchTools>,
}

#[derive(Debug, Clone, PartialEq, serde::Deserialize)]
pub struct SearchTools {
    pub searxng_url: String,
}

#[derive(Debug, Clone, PartialEq, serde::Deserialize)]
pub struct FetchTools {
    #[serde(default = "default_fetch_max")]
    pub max_length: usize,
}

fn default_fetch_max() -> usize {
    20_000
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
    /// State-dialect overrides (design.md §4.2) — the tools plane's rule:
    /// known shapes are the defaults, config wins when an engine differs.
    #[serde(default)]
    pub state: Option<StateConfig>,
    #[serde(default)]
    pub log: Option<String>,
    #[serde(default)]
    pub post_swap: Vec<String>,
    #[serde(default)]
    pub tools: Option<EngineTools>,
}

/// Per-engine state-dialect overrides: the load-state report path and the
/// load/unload endpoints. Absent ⇒ the auto dialects (oMLX's
/// `/v1/models/status` overlay; router-then-oMLX load/unload probing).
#[derive(Debug, Clone, Default, PartialEq, serde::Deserialize)]
pub struct StateConfig {
    #[serde(default = "default_status_path")]
    pub status_path: String,
    #[serde(default)]
    pub load: Option<StateEndpoint>,
    #[serde(default)]
    pub unload: Option<StateEndpoint>,
}

fn default_status_path() -> String {
    "/v1/models/status".into()
}

/// One load/unload endpoint: a path template and an optional body template.
/// `{model}` expands in the path and in any string inside the body; no body
/// configured ⇒ an empty body (the oMLX style).
#[derive(Debug, Clone, PartialEq, serde::Deserialize)]
pub struct StateEndpoint {
    pub path: String,
    #[serde(default)]
    pub body: Option<serde_json::Value>,
}

impl StateEndpoint {
    /// `(path, body)` with `{model}` expanded.
    pub fn render(&self, model: &str) -> (String, String) {
        let path = self.path.replace("{model}", model);
        let body = match &self.body {
            None => String::new(),
            Some(v) => serde_json::to_string(&expand_model(v, model)).unwrap_or_default(),
        };
        (path, body)
    }
}

fn expand_model(v: &serde_json::Value, model: &str) -> serde_json::Value {
    use serde_json::Value;
    match v {
        Value::String(s) => Value::String(s.replace("{model}", model)),
        Value::Array(a) => Value::Array(a.iter().map(|x| expand_model(x, model)).collect()),
        Value::Object(o) => Value::Object(
            o.iter()
                .map(|(k, x)| (k.clone(), expand_model(x, model)))
                .collect(),
        ),
        other => other.clone(),
    }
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
#[derive(Debug, Clone, Default, PartialEq, serde::Deserialize)]
pub struct Config {
    #[serde(default = "default_listen")]
    pub listen: String,
    #[serde(default = "default_port")]
    pub port: u16,
    #[serde(default)]
    pub token_file: Option<String>,
    #[serde(default)]
    pub api_key_file: Option<String>,
    #[serde(default)]
    pub tools: Option<ToolsConfig>,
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
    /// Every path considered, in precedence order. With an explicit path or
    /// `$SWITCHCHAT_CONFIG` that single path is the only candidate (an explicit
    /// miss is an error worth reporting, not something to fall through).
    pub fn candidate_paths(explicit: Option<&Path>) -> Vec<PathBuf> {
        if let Some(p) = explicit {
            return vec![p.to_path_buf()];
        }
        if let Ok(p) = std::env::var("SWITCHCHAT_CONFIG") {
            return vec![expand_tilde(&p)];
        }
        vec![
            expand_tilde("~/.config/switchchat/engines.json"),
            PathBuf::from("engines.json"),
        ]
    }

    /// Resolve the config path: explicit > `$SWITCHCHAT_CONFIG` >
    /// `~/.config/switchchat/engines.json` > `./engines.json`. An explicit or
    /// env path is the answer whether or not it exists (the caller reports the
    /// miss, naming the file); otherwise first existing wins, defaulting to
    /// the home path — what a missing config reports on.
    pub fn resolve_path(explicit: Option<&Path>) -> PathBuf {
        if let Some(p) = explicit {
            return p.to_path_buf();
        }
        if let Ok(p) = std::env::var("SWITCHCHAT_CONFIG") {
            return expand_tilde(&p);
        }
        let home = expand_tilde("~/.config/switchchat/engines.json");
        if home.exists() {
            return home;
        }
        let repo = PathBuf::from("engines.json");
        if repo.exists() {
            return repo;
        }
        home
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

/// Generate the token file if missing (design.md §7: "generated once").
///
/// Called by `serve` on startup. Returns `Some(token)` when this run created
/// it, `None` when the file already existed — or no `token_file` is
/// configured (then the gate stays open: the dev hatch is opting out by
/// removing the key from engines.json).
///
/// 16 bytes, hex-encoded; the file is 0600 — it's a credential. The source
/// is `/dev/urandom` where it exists; Windows has no such file, and a
/// configured-but-uncreatable token would otherwise fail *silently* — the
/// gate reads a missing file as "open", the dev hatch by accident. The
/// fallback seeds an xorshift from the clock, the pid, and a stack address:
/// not cryptographic, but a LAN token for a single-user tool, and loud
/// beats invisible.
pub fn ensure_token(cfg: &Config) -> std::io::Result<Option<String>> {
    let Some(file) = &cfg.token_file else {
        return Ok(None);
    };
    let path = expand_tilde(file);
    if path.exists() {
        return Ok(None);
    }

    let mut buf = [0u8; 16];
    match std::fs::File::open("/dev/urandom") {
        Ok(mut f) => {
            use std::io::Read as _;
            f.read_exact(&mut buf)?;
        }
        Err(_) => random_bytes_fallback(&mut buf),
    }
    let token: String = buf.iter().map(|b| format!("{b:02x}")).collect();

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&path, format!("{token}\n"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(Some(token))
}

/// The no-`/dev/urandom` fallback (Windows): xorshift64\* seeded from the
/// clock, the pid, and a stack address. Not cryptographic — see ensure_token.
fn random_bytes_fallback(buf: &mut [u8; 16]) {
    use std::time::{SystemTime, UNIX_EPOCH};
    let mut seed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    seed ^= (std::process::id() as u64) << 32;
    seed ^= buf.as_ptr() as u64;
    for b in buf.iter_mut() {
        seed ^= seed >> 30;
        seed = seed.wrapping_mul(0xbf58476d1ce4e5b9);
        seed ^= seed >> 27;
        seed = seed.wrapping_mul(0x94d049bb133111eb);
        seed ^= seed >> 31;
        *b = seed as u8;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn real_config() -> Config {
        // The full-schema fixture, not the repo-root example: the tests assert
        // the schema (registry sources, service labels, remote engines, tool
        // planes), and the root engines.json is now the shipped minimal example.
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/engines.json");
        Config::from_path(&path).expect("fixture parses")
    }

    fn by_name(cfg: &Config) -> HashMap<&str, &Engine> {
        cfg.engines.iter().map(|e| (e.name.as_str(), e)).collect()
    }

    #[test]
    fn parses_the_engines() {
        let cfg = real_config();
        assert_eq!(cfg.engines.len(), 3);
        let names: Vec<&str> = cfg.engines.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["LLAMA.CPP", "OMLX", "SPLASH"]);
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
        assert_eq!(llama.service.systemd.as_deref(), Some("llama-server"));
        assert!(llama.is_local());

        // SPLASH is a remote registry-driven engine: chat + status only.
        let splash = e["SPLASH"];
        assert_eq!(splash.port, 8082);
        assert!(!splash.is_local());
        assert_eq!(
            splash.service.launchd.as_deref(),
            Some("com.local.splash-server")
        );
        assert!(matches!(splash.tools, Some(EngineTools::Off(false))));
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
                assert_eq!(file, "~/splash-models.json");
                assert_eq!(
                    current_key_file.as_deref(),
                    Some("~/.config/switchchat/splash-model")
                );
            }
            other => panic!("expected Registry, got {other:?}"),
        }
    }

    #[test]
    fn machine_config_wins_over_repo_example() {
        // No explicit path / env: the machine config is tried first, the
        // repo-root example last — a clone must not shadow ~/.config.
        let paths = Config::candidate_paths(None);
        assert_eq!(paths.len(), 2);
        assert!(paths[0].ends_with(".config/switchchat/engines.json"));
        assert_eq!(paths[1], PathBuf::from("engines.json"));
    }

    #[test]
    fn state_block_parses_and_renders() {
        let cfg = real_config();
        let omlx = by_name(&cfg)["OMLX"];
        let state = omlx.state.as_ref().expect("OMLX carries a state block");
        assert_eq!(state.status_path, "/v1/models/status");
        // A body-less endpoint: the oMLX style — expanded path, empty body.
        let (path, body) = state.load.as_ref().unwrap().render("qwen-3b-4090");
        assert_eq!(path, "/v1/models/qwen-3b-4090/load");
        assert_eq!(body, "");
        // A body template expands {model} at any depth; no template ⇒ "".
        let ep = StateEndpoint {
            path: "/internal/warm/{model}".into(),
            body: Some(serde_json::json!({ "model": "{model}", "opts": { "tag": "{model}" } })),
        };
        let (path, body) = ep.render("qwen-3b-4090");
        assert_eq!(path, "/internal/warm/qwen-3b-4090");
        assert_eq!(
            body,
            r#"{"model":"qwen-3b-4090","opts":{"tag":"qwen-3b-4090"}}"#
        );
        // Engines without a state block: None — the auto dialects apply.
        assert!(by_name(&cfg)["LLAMA.CPP"].state.is_none());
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
            tools: None,
            engines: vec![],
        };
        assert_eq!(cfg.api_key().unwrap().as_deref(), Some("sk-first-line"));
        std::fs::remove_file(&kf).ok();
    }

    #[test]
    fn ensure_token_generates_once() {
        let dir = std::env::temp_dir().join("switchchat-test-ensure-token");
        std::fs::remove_dir_all(&dir).ok();
        let tok_path = dir.join("token");
        let cfg = Config {
            listen: "0.0.0.0".into(),
            port: 8083,
            token_file: Some(tok_path.display().to_string()),
            api_key_file: None,
            tools: None,
            engines: vec![],
        };

        // First run: generates a 32-hex-char token, 0600, trailing newline.
        let first = super::ensure_token(&cfg).unwrap();
        let token = first.as_deref().expect("generated");
        assert_eq!(token.len(), 32);
        assert!(token.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(
            std::fs::read_to_string(&tok_path).unwrap(),
            format!("{token}\n")
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&tok_path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        // The gate reads back exactly what was generated.
        assert_eq!(cfg.token().unwrap().as_deref(), Some(token));

        // Second run: left alone.
        assert!(super::ensure_token(&cfg).unwrap().is_none());

        // No token_file configured → the dev hatch: nothing to generate.
        let open = Config {
            token_file: None,
            ..cfg.clone()
        };
        assert!(super::ensure_token(&open).unwrap().is_none());

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn fallback_bytes_are_sane() {
        // The no-/dev/urandom path: 16 bytes, and not all the same seed.
        let mut a = [0u8; 16];
        let mut b = [0u8; 16];
        super::random_bytes_fallback(&mut a);
        super::random_bytes_fallback(&mut b);
        assert_ne!(a, b);
        assert!(a.iter().any(|&x| x != 0));
    }
}
