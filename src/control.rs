//! The control module — everything that *acts* on an engine (design.md §2.3).
//!
//! Lifecycle (`start`/`stop`/`restart` via launchd or a systemd user unit),
//! the Splash swap (key file → kickstart → `post_swap` → wait for the
//! served name), and model load/unload (router `/models/*`, oMLX
//! `/v1/models/{id}/*`).
//!
//! The architecture is three injectable primitives behind one trait:
//!
//! - [`Cmd`]  — run a program (`launchctl`, `systemctl`, `sh -c`, `id`)
//! - [`Http`] — engine calls (`/v1/models` polling, load/unload)
//! - [`Clock`] — the poll loop's sleep
//!
//! [`Control`] sequences them; [`Controller`] is the seam `ctl`, the v2
//! endpoints, and the TUI all read. Tests swap in fakes and assert the
//! *sequences* — a swap that wrote the key, kicked, synced, and waited in
//! the right order, without touching launchd or systemctl.
//!
//! Port contention: dropped as a feature (it existed only for the
//! llama.cpp↔preprod `:8080` pair; see the conversation record).

use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::config::{Config, Engine, ModelSource, Result, expand_tilde};

// ── the seam ──────────────────────────────────────────────────────────────

/// The public contract: `ctl`, endpoints, and the TUI speak this.
pub trait Controller: Send + Sync {
    fn start(&self, engine: &Engine) -> Result<()>;
    fn stop(&self, engine: &Engine) -> Result<()>;
    fn restart(&self, engine: &Engine) -> Result<()>;
    /// Splash-style swap: write the registry key, restart, run `post_swap`,
    /// wait for the served name to announce.
    fn swap(&self, engine: &Engine, key: &str) -> Result<()>;
    fn load_model(&self, engine: &Engine, model: &str) -> Result<()>;
    fn unload_model(&self, engine: &Engine, model: &str) -> Result<()>;
}

// ── primitives ────────────────────────────────────────────────────────────

/// A finished program run. Programs always "run" — failure is a code.
#[derive(Debug, Clone)]
pub struct Outcome {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl Outcome {
    fn ok(&self) -> bool {
        self.code == 0
    }
}

pub trait Cmd: Send + Sync {
    fn run(&self, program: &str, args: &[String]) -> Outcome;
}

/// An HTTP result. `status: 0` is a transport failure (down/refused).
#[derive(Debug, Clone)]
pub struct HttpOutcome {
    pub status: u16,
    pub body: String,
}

impl HttpOutcome {
    fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

pub trait Http: Send + Sync {
    fn get(&self, url: &str, key: Option<&str>) -> HttpOutcome;
    fn post(&self, url: &str, key: Option<&str>, body: &str) -> HttpOutcome;
}

pub trait Clock: Send + Sync {
    fn sleep(&self, d: Duration);
}

// ── real implementations ──────────────────────────────────────────────────

struct RealCmd;

impl Cmd for RealCmd {
    fn run(&self, program: &str, args: &[String]) -> Outcome {
        match std::process::Command::new(program).args(args).output() {
            Ok(o) => Outcome {
                code: o.status.code().unwrap_or(-1),
                stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
                stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
            },
            Err(e) => Outcome {
                code: -1,
                stdout: String::new(),
                stderr: e.to_string(),
            },
        }
    }
}

struct RealHttp;

impl RealHttp {
    fn call(&self, method: &str, url: &str, key: Option<&str>, body: Option<&str>) -> HttpOutcome {
        // Reads are generous: a cold 60 GB load blocks the POST for minutes.
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(3))
            .timeout_read(Duration::from_secs(600))
            .build();
        let req = if method == "POST" {
            agent.post(url)
        } else {
            agent.get(url)
        };
        let req = match key {
            Some(k) => req.set("Authorization", &format!("Bearer {k}")),
            None => req,
        };
        let sent = if method == "POST" {
            req.send_string(body.unwrap_or(""))
        } else {
            req.call()
        };
        match sent {
            Ok(resp) => HttpOutcome {
                status: resp.status(),
                body: resp.into_string().unwrap_or_default(),
            },
            Err(ureq::Error::Status(code, resp)) => HttpOutcome {
                status: code,
                body: resp.into_string().unwrap_or_default(),
            },
            Err(e) => HttpOutcome {
                status: 0,
                body: e.to_string(),
            },
        }
    }
}

impl Http for RealHttp {
    fn get(&self, url: &str, key: Option<&str>) -> HttpOutcome {
        self.call("GET", url, key, None)
    }
    fn post(&self, url: &str, key: Option<&str>, body: &str) -> HttpOutcome {
        self.call("POST", url, key, Some(body))
    }
}

struct RealClock;

impl Clock for RealClock {
    fn sleep(&self, d: Duration) {
        std::thread::sleep(d);
    }
}

/// The registry's `default` key — for swap callers that name no key
/// (`ctl swap ENGINE`, `POST …/swap` with no `{key}`).
pub fn default_swap_key(engine: &Engine) -> Option<String> {
    let ModelSource::Registry { file, .. } = &engine.models else {
        return None;
    };
    let text = std::fs::read_to_string(expand_tilde(file)).ok()?;
    let reg: Value = serde_json::from_str(&text).ok()?;
    reg.get("default")?.as_str().map(String::from)
}

// ── the sequencer ─────────────────────────────────────────────────────────

/// Default swap poll: every 2s for up to 300s (design §2.3: big models
/// load in minutes).
const SWAP_POLL_INTERVAL: Duration = Duration::from_secs(2);
const SWAP_POLL_TIMEOUT: Duration = Duration::from_secs(300);

/// How an engine's service is managed: a launchd job (macOS) or a systemd
/// user unit (Linux). The string is the job/unit label.
enum Manager {
    Launchd(String),
    Systemd(String),
}

pub struct Control {
    cfg: Config,
    cmd: Box<dyn Cmd>,
    http: Box<dyn Http>,
    clock: Box<dyn Clock>,
    uid: String,
    poll_interval: Duration,
    poll_timeout: Duration,
}

impl Control {
    /// The production controller: real launchctl, real HTTP, real clock.
    pub fn live(cfg: Config) -> Control {
        let cmd = RealCmd;
        let uid = cmd.run("id", &["-u".to_string()]).stdout.trim().to_string();
        Control {
            cfg,
            cmd: Box::new(cmd),
            http: Box::new(RealHttp),
            clock: Box::new(RealClock),
            uid,
            poll_interval: SWAP_POLL_INTERVAL,
            poll_timeout: SWAP_POLL_TIMEOUT,
        }
    }

    /// Test constructor: injected primitives, shrinkable poll window.
    pub fn new(
        cfg: Config,
        cmd: Box<dyn Cmd>,
        http: Box<dyn Http>,
        clock: Box<dyn Clock>,
        uid: &str,
        poll: (Duration, Duration),
    ) -> Control {
        Control {
            cfg,
            cmd,
            http,
            clock,
            uid: uid.to_string(),
            poll_interval: poll.0,
            poll_timeout: poll.1,
        }
    }

    fn domain(&self, label: &str) -> String {
        format!("gui/{}/{}", self.uid, label)
    }

    /// The manager that runs an engine's service, and its label.
    fn manager_of(engine: &Engine) -> Result<Manager> {
        Self::manager_preferring(engine, cfg!(target_os = "macos"))
    }

    /// Both labels declared (a migration window): the host platform's
    /// manager wins — a launchd label on Linux or a systemd label on macOS
    /// is a stale declaration or a hand-rolled oddity. One declared: that
    /// one, on any host. Neither: the honest error.
    fn manager_preferring(engine: &Engine, macos: bool) -> Result<Manager> {
        let launchd = engine.service.launchd.as_deref();
        let systemd = engine.service.systemd.as_deref();
        let (first, second) = if macos {
            (launchd, systemd)
        } else {
            (systemd, launchd)
        };
        match first.or(second) {
            Some(l) if Some(l) == launchd => Ok(Manager::Launchd(l.to_string())),
            Some(l) => Ok(Manager::Systemd(l.to_string())),
            None => Err(format!(
                "{}: no service label configured — service.launchd (launchd) or service.systemd (a systemd user unit)",
                engine.name
            )
            .into()),
        }
    }

    fn is_loaded(&self, label: &str) -> bool {
        self.cmd
            .run("launchctl", &["print".into(), self.domain(label)])
            .ok()
    }

    fn kickstart(&self, label: &str, kill: bool) -> Result<()> {
        let mut args = vec!["kickstart".to_string()];
        if kill {
            args.push("-k".to_string());
        }
        args.push(self.domain(label));
        let out = self.cmd.run("launchctl", &args);
        if out.ok() {
            Ok(())
        } else {
            Err(format!(
                "launchctl kickstart {} failed ({}): {}",
                self.domain(label),
                out.code,
                out.stderr.trim()
            )
            .into())
        }
    }

    fn bootstrap(&self, label: &str) -> Result<()> {
        let plist = expand_tilde(&format!("~/Library/LaunchAgents/{label}.plist"));
        // bootstrap's domain-target is gui/<uid> — the service id lives in
        // the plist path argument, NOT in the domain (that's kickstart's form).
        let out = self.cmd.run(
            "launchctl",
            &[
                "bootstrap".into(),
                format!("gui/{}", self.uid),
                plist.display().to_string(),
            ],
        );
        if out.ok() {
            Ok(())
        } else {
            Err(format!(
                "launchctl bootstrap gui/{} failed ({}): {}",
                self.uid,
                out.code,
                out.stderr.trim()
            )
            .into())
        }
    }

    fn bootout(&self, label: &str) -> Result<()> {
        let out = self
            .cmd
            .run("launchctl", &["bootout".into(), self.domain(label)]);
        if out.ok() {
            Ok(())
        } else {
            Err(format!(
                "launchctl bootout {} failed ({}): {}",
                self.domain(label),
                out.code,
                out.stderr.trim()
            )
            .into())
        }
    }

    /// A systemd user unit. start/stop/restart are idempotent — no
    /// bootstrap/kickstart dance (the manager loads the unit, not us), and
    /// `restart` on an inactive unit starts it. `--user`: the engines are
    /// user units (as is switchchat's own service).
    fn systemctl(&self, verb: &str, unit: &str) -> Result<()> {
        let out = self
            .cmd
            .run("systemctl", &["--user".into(), verb.into(), unit.into()]);
        if out.ok() {
            Ok(())
        } else {
            Err(format!(
                "systemctl --user {verb} {unit} failed ({}): {}",
                out.code,
                out.stderr.trim()
            )
            .into())
        }
    }

    /// The registry for a swap-capable engine, parsed.
    fn registry_of(engine: &Engine) -> Result<(Value, Option<String>)> {
        match &engine.models {
            ModelSource::Registry {
                file,
                current_key_file,
            } => {
                let text = std::fs::read_to_string(expand_tilde(file))
                    .map_err(|e| format!("registry {file}: {e}"))?;
                let reg: Value =
                    serde_json::from_str(&text).map_err(|e| format!("registry {file}: {e}"))?;
                Ok((reg, current_key_file.clone()))
            }
            _ => Err(format!("{}: swap needs a registry source", engine.name).into()),
        }
    }
}

impl Controller for Control {
    fn start(&self, engine: &Engine) -> Result<()> {
        match Self::manager_of(engine)? {
            Manager::Launchd(label) => {
                if self.is_loaded(&label) {
                    self.kickstart(&label, false)
                } else {
                    // bootstrap only *loads* the job definition — with
                    // RunAtLoad=false (our plists) nothing runs until a
                    // kickstart follows.
                    self.bootstrap(&label)?;
                    self.kickstart(&label, false)
                }
            }
            Manager::Systemd(unit) => self.systemctl("start", &unit),
        }
    }

    fn stop(&self, engine: &Engine) -> Result<()> {
        match Self::manager_of(engine)? {
            Manager::Launchd(label) => self.bootout(&label),
            Manager::Systemd(unit) => self.systemctl("stop", &unit),
        }
    }

    fn restart(&self, engine: &Engine) -> Result<()> {
        match Self::manager_of(engine)? {
            Manager::Launchd(label) => {
                if self.is_loaded(&label) {
                    self.kickstart(&label, true)
                } else {
                    self.bootstrap(&label)?;
                    self.kickstart(&label, false)
                }
            }
            Manager::Systemd(unit) => self.systemctl("restart", &unit),
        }
    }

    fn swap(&self, engine: &Engine, key: &str) -> Result<()> {
        // 1. the registry, and the key must exist in it
        let (reg, current_key_file) = Self::registry_of(engine)?;
        let models = reg
            .get("models")
            .and_then(Value::as_object)
            .ok_or("registry: no models object")?;
        let entry = models.get(key).ok_or_else(|| {
            let mut known: Vec<&str> = models.keys().map(String::as_str).collect();
            known.sort();
            format!("unknown model key '{key}'; known: {}", known.join(", "))
        })?;
        let served = entry
            .get("served_name")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("registry entry '{key}': no served_name"))?
            .to_string();

        // 2. write the current-key file
        let key_file = current_key_file
            .as_deref()
            .map(expand_tilde)
            .ok_or("registry: no current_key_file configured")?;
        if let Some(parent) = key_file.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&key_file, format!("{key}\n"))
            .map_err(|e| format!("write {}: {e}", key_file.display()))?;

        // 3. restart the engine (kickstart -k when loaded, bootstrap when not)
        self.restart(engine)?;

        // 4. post_swap hooks (pi-sync & friends) — warned, not fatal: the
        //    engine restart is what matters; a failed sync is recoverable.
        for command in &engine.post_swap {
            let out = self.cmd.run("sh", &["-c".into(), command.clone()]);
            if !out.ok() {
                eprintln!(
                    "switchchat: post_swap `{command}` failed ({}): {}",
                    out.code,
                    out.stderr.trim()
                );
            }
        }

        // 5. wait for the served name to announce
        let api_key = self.cfg.api_key().ok().flatten();
        let started = Instant::now();
        let deadline = started + self.poll_timeout;
        let url = format!("{}/v1/models", engine.base_url());
        loop {
            let resp = self.http.get(&url, api_key.as_deref());
            if resp.ok() {
                let announced = resp
                    .body
                    .parse::<Value>()
                    .ok()
                    .and_then(|v| {
                        v.get("data").and_then(Value::as_array).map(|arr| {
                            arr.iter().any(|m| {
                                m.get("id").and_then(Value::as_str) == Some(served.as_str())
                            })
                        })
                    })
                    .unwrap_or(false);
                if announced {
                    return Ok(());
                }
            }
            if Instant::now() >= deadline {
                return Err(format!(
                    "{}: '{served}' did not announce within {}s",
                    engine.name,
                    self.poll_timeout.as_secs()
                )
                .into());
            }
            self.clock.sleep(self.poll_interval);
        }
    }

    fn load_model(&self, engine: &Engine, model: &str) -> Result<()> {
        self.load_or_unload(engine, model, "load")
    }

    fn unload_model(&self, engine: &Engine, model: &str) -> Result<()> {
        self.load_or_unload(engine, model, "unload")
    }
}

impl Control {
    /// Load/unload: an explicit `state` block wins (§4.2 — the tools plane's
    /// rule: config override, then known shapes) — one POST, no probing.
    /// Otherwise auto: the router answers `POST /models/{op}` with a JSON
    /// body; oMLX answers `POST /v1/models/{id}/{op}` with nothing. Splash
    /// answers neither — it loads via swap, which is correct.
    fn load_or_unload(&self, engine: &Engine, model: &str, op: &str) -> Result<()> {
        let key = self.cfg.api_key().ok().flatten();
        let base = engine.base_url();

        if let Some(ep) = engine.state.as_ref().and_then(|s| match op {
            "load" => s.load.as_ref(),
            _ => s.unload.as_ref(),
        }) {
            let (path, body) = ep.render(model);
            let resp = self
                .http
                .post(&format!("{base}{path}"), key.as_deref(), &body);
            if resp.ok() {
                return Ok(());
            }
            return Err(format!(
                "{op} {model} on {}: POST {path} → {}",
                engine.name, resp.status
            )
            .into());
        }

        let router = self.http.post(
            &format!("{base}/models/{op}"),
            key.as_deref(),
            &json!({ "model": model }).to_string(),
        );
        if router.ok() {
            return Ok(());
        }
        if router.status == 404 || router.status == 405 {
            let omlx = self.http.post(
                &format!("{base}/v1/models/{model}/{op}"),
                key.as_deref(),
                "",
            );
            if omlx.ok() {
                return Ok(());
            }
            return Err(format!(
                "{op} {model} on {}: router {} / omlx {}: {}",
                engine.name,
                router.status,
                omlx.status,
                omlx.body.trim()
            )
            .into());
        }
        Err(format!(
            "{op} {model} on {}: {} {}",
            engine.name,
            router.status,
            router.body.trim()
        )
        .into())
    }
}

// ── tests ─────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};

    // ── fakes ─────────────────────────────────────────────────────────────
    //
    // Scripted primitives with shared log handles: the test keeps the Arc,
    // moves the fake into the controller, then asserts on the *sequence*.

    struct FakeCmd {
        log: Arc<Mutex<Vec<String>>>,
        rules: BTreeMap<String, Vec<Outcome>>,
        default: Outcome,
    }

    impl FakeCmd {
        fn new() -> (FakeCmd, Arc<Mutex<Vec<String>>>) {
            let log = Arc::new(Mutex::new(Vec::new()));
            (
                FakeCmd {
                    log: log.clone(),
                    rules: BTreeMap::new(),
                    default: Outcome {
                        code: 0,
                        stdout: String::new(),
                        stderr: String::new(),
                    },
                },
                log,
            )
        }
        fn rule(&mut self, key: &str, code: i32) -> &mut FakeCmd {
            self.rules.insert(
                key.to_string(),
                vec![Outcome {
                    code,
                    stdout: String::new(),
                    stderr: format!("stderr for: {key}"),
                }],
            );
            self
        }
    }

    impl Cmd for FakeCmd {
        fn run(&self, program: &str, args: &[String]) -> Outcome {
            let mut line = program.to_string();
            for a in args {
                line.push(' ');
                line.push_str(a);
            }
            self.log.lock().unwrap().push(line.clone());
            self.rules
                .get(&line)
                .map(|v| v[0].clone())
                .unwrap_or_else(|| self.default.clone())
        }
    }

    struct FakeHttp {
        log: Arc<Mutex<Vec<String>>>,
        rules: Mutex<BTreeMap<String, Vec<HttpOutcome>>>,
    }

    impl FakeHttp {
        fn new() -> (FakeHttp, Arc<Mutex<Vec<String>>>) {
            let log = Arc::new(Mutex::new(Vec::new()));
            (
                FakeHttp {
                    log: log.clone(),
                    rules: Mutex::new(BTreeMap::new()),
                },
                log,
            )
        }
        fn rule(&mut self, key: &str, responses: Vec<HttpOutcome>) -> &mut FakeHttp {
            self.rules
                .lock()
                .unwrap()
                .insert(key.to_string(), responses);
            self
        }
        fn has_rule(&self, line: &str) -> bool {
            self.rules.lock().unwrap().contains_key(line)
        }
        /// Peek, then rotate: a two-response rule yields response 1 on the
        /// first call and response 2 on the second (and cycles after).
        fn respond(&self, line: &str) -> HttpOutcome {
            let mut rules = self.rules.lock().unwrap();
            if let Some(v) = rules.get_mut(line) {
                let out = v[0].clone();
                if v.len() > 1 {
                    v.rotate_left(1);
                }
                return out;
            }
            ho(200, "{}")
        }
    }

    fn ho(status: u16, body: &str) -> HttpOutcome {
        HttpOutcome {
            status,
            body: body.to_string(),
        }
    }

    fn models_body(ids: &[&str]) -> String {
        json!({ "data": ids.iter().map(|id| json!({ "id": id })).collect::<Vec<_>>() }).to_string()
    }

    impl Http for FakeHttp {
        fn get(&self, url: &str, _key: Option<&str>) -> HttpOutcome {
            let line = format!("GET {url}");
            let out = self.respond(&line);
            // log the request *and* what came back — the swap test asserts
            // on the poll sequence (old announcement, then the new one)
            self.log
                .lock()
                .unwrap()
                .push(format!("{line} → {} {}", out.status, out.body));
            out
        }
        fn post(&self, url: &str, _key: Option<&str>, body: &str) -> HttpOutcome {
            let line = format!("POST {url}");
            self.log.lock().unwrap().push(format!("{line} {body}"));
            // rule lookup: "POST url" first, then the bare url
            let key = if self.has_rule(&line) {
                line
            } else {
                url.to_string()
            };
            self.respond(&key)
        }
    }

    #[derive(Default)]
    struct FakeClock {
        sleeps: Mutex<Vec<Duration>>,
    }

    impl Clock for FakeClock {
        fn sleep(&self, d: Duration) {
            self.sleeps.lock().unwrap().push(d);
        }
    }

    // ── fixtures ──────────────────────────────────────────────────────────

    struct TempDir(std::path::PathBuf);
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A registry engine + key file + temp dir, all in one.
    fn swap_fixture(tag: &str) -> (Config, Engine, TempDir) {
        let dir = std::env::temp_dir().join(format!("switchchat-ctl-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let reg_path = dir.join("registry.json");
        std::fs::write(
            &reg_path,
            json!({
                "default": "alpha",
                "models": {
                    "alpha": { "model": "local/alpha", "served_name": "Alpha-Served" },
                    "beta":  { "model": "local/beta",  "served_name": "Beta-Served" }
                }
            })
            .to_string(),
        )
        .unwrap();
        let engine = Engine {
            name: "SPLASH".into(),
            short: "s".into(),
            host: "localhost".into(),
            port: 8082,
            models: ModelSource::Registry {
                file: reg_path.display().to_string(),
                current_key_file: Some(dir.join("current-key").display().to_string()),
            },
            service: crate::config::Service {
                launchd: Some("com.local.splash-server".into()),
                systemd: None,
            },
            state: None,
            log: None,
            post_swap: vec!["/bin/echo synced".into()],
            tools: None,
        };
        let cfg = Config {
            listen: "127.0.0.1".into(),
            port: 8083,
            token_file: None,
            api_key_file: None,
            tools: None,
            engines: vec![engine.clone()],
        };
        (cfg, engine, TempDir(dir))
    }

    const LABEL: &str = "com.local.splash-server";
    const PRINT: &str = "launchctl print gui/501/com.local.splash-server";

    fn controller(cfg: Config, cmd: FakeCmd, http: FakeHttp, clock: FakeClock) -> Control {
        Control::new(
            cfg,
            Box::new(cmd),
            Box::new(http),
            Box::new(clock),
            "501",
            (Duration::from_millis(1), Duration::from_secs(2)),
        )
    }

    // ── lifecycle ─────────────────────────────────────────────────────────

    #[test]
    fn start_kickstarts_when_loaded() {
        let (cfg, engine, _dir) = swap_fixture("start-loaded");
        let (mut cmd, log) = FakeCmd::new();
        cmd.rule(PRINT, 0);
        let ctrl = controller(cfg, cmd, FakeHttp::new().0, FakeClock::default());
        ctrl.start(&engine).unwrap();
        let calls = log.lock().unwrap().clone();
        assert_eq!(
            calls,
            vec![
                PRINT.to_string(),
                "launchctl kickstart gui/501/com.local.splash-server".to_string(),
            ]
        );
    }

    #[test]
    fn start_bootstraps_then_kickstarts_when_not_loaded() {
        let (cfg, engine, _dir) = swap_fixture("start-cold");
        let (mut cmd, log) = FakeCmd::new();
        cmd.rule(PRINT, 113); // "Could not find service"
        let ctrl = controller(cfg, cmd, FakeHttp::new().0, FakeClock::default());
        ctrl.start(&engine).unwrap();
        let calls = log.lock().unwrap().clone();
        assert_eq!(calls.len(), 3, "{calls:?}");
        assert!(calls[0].starts_with("launchctl print"));
        assert!(calls[1].starts_with("launchctl bootstrap"), "{calls:?}");
        // bootstrap loads the definition; the kickstart is what RUNS it
        // (RunAtLoad=false on our plists)
        assert_eq!(
            calls[2],
            "launchctl kickstart gui/501/com.local.splash-server"
        );
    }

    #[test]
    fn stop_bootouts() {
        let (cfg, engine, _dir) = swap_fixture("stop");
        let (cmd, log) = FakeCmd::new();
        let ctrl = controller(cfg, cmd, FakeHttp::new().0, FakeClock::default());
        ctrl.stop(&engine).unwrap();
        assert_eq!(
            log.lock().unwrap().clone(),
            vec!["launchctl bootout gui/501/com.local.splash-server".to_string()]
        );
    }

    #[test]
    fn restart_kickstarts_k_when_loaded() {
        let (cfg, engine, _dir) = swap_fixture("restart");
        let (mut cmd, log) = FakeCmd::new();
        cmd.rule(PRINT, 0);
        let ctrl = controller(cfg, cmd, FakeHttp::new().0, FakeClock::default());
        ctrl.restart(&engine).unwrap();
        assert!(
            log.lock()
                .unwrap()
                .contains(&"launchctl kickstart -k gui/501/com.local.splash-server".to_string())
        );
    }

    #[test]
    fn start_without_a_label_errors() {
        let (mut cfg, mut engine, _dir) = swap_fixture("nolabel");
        engine.service.launchd = None;
        engine.service.systemd = None;
        cfg.engines = vec![engine.clone()];
        let (cmd, _log) = FakeCmd::new();
        let ctrl = controller(cfg, cmd, FakeHttp::new().0, FakeClock::default());
        let err = ctrl.start(&engine).unwrap_err().to_string();
        assert!(err.contains("no service label"), "{err}");
    }

    // ── swap ──────────────────────────────────────────────────────────────

    #[test]
    fn swap_runs_the_full_sequence() {
        let (cfg, engine, dir) = swap_fixture("swap");
        let (mut cmd, cmd_log) = FakeCmd::new();
        cmd.rule(PRINT, 0); // loaded → kickstart -k
        let (mut http, http_log) = FakeHttp::new();
        // poll 1: old model still announced · poll 2: the new one
        http.rule(
            "GET http://localhost:8082/v1/models",
            vec![
                ho(200, &models_body(&["Alpha-Served"])),
                ho(200, &models_body(&["Beta-Served"])),
            ],
        );
        let ctrl = controller(cfg, cmd, http, FakeClock::default());
        ctrl.swap(&engine, "beta").unwrap();

        // 1. the key file says beta
        let key = std::fs::read_to_string(dir.0.join("current-key")).unwrap();
        assert_eq!(key.trim(), "beta");

        // 2. the command sequence: print → kickstart -k → post_swap
        let calls = cmd_log.lock().unwrap().clone();
        assert_eq!(
            calls,
            vec![
                PRINT.to_string(),
                "launchctl kickstart -k gui/501/com.local.splash-server".to_string(),
                "sh -c /bin/echo synced".to_string(),
            ]
        );

        // 3. two polls, old then new
        let polls = http_log.lock().unwrap().clone();
        assert_eq!(polls.len(), 2);
        assert!(polls[0].contains("Alpha-Served"));
        assert!(polls[1].contains("Beta-Served"));
    }

    #[test]
    fn swap_tolerates_a_restarting_engine() {
        let (cfg, engine, _dir) = swap_fixture("swap-restart");
        let (mut cmd, _log) = FakeCmd::new();
        cmd.rule(PRINT, 0);
        let (mut http, _hlog) = FakeHttp::new();
        // connection refused while the engine cycles, then the announcement
        http.rule(
            "GET http://localhost:8082/v1/models",
            vec![
                ho(0, "connection refused"),
                ho(0, "connection refused"),
                ho(200, &models_body(&["Beta-Served"])),
            ],
        );
        let ctrl = controller(cfg, cmd, http, FakeClock::default());
        ctrl.swap(&engine, "beta").unwrap();
    }

    #[test]
    fn swap_unknown_key_lists_known() {
        let (cfg, engine, _dir) = swap_fixture("swap-bad");
        let (mut cmd, _log) = FakeCmd::new();
        cmd.rule(PRINT, 0);
        let ctrl = controller(cfg, cmd, FakeHttp::new().0, FakeClock::default());
        let err = ctrl.swap(&engine, "gamma").unwrap_err().to_string();
        assert!(err.contains("unknown model key 'gamma'"), "{err}");
        assert!(err.contains("alpha, beta"), "{err}");
    }

    #[test]
    fn swap_timeout_when_never_announced() {
        let (cfg, engine, dir) = swap_fixture("swap-timeout");
        let (mut cmd, _log) = FakeCmd::new();
        cmd.rule(PRINT, 0);
        let (mut http, _hlog) = FakeHttp::new();
        http.rule(
            "GET http://localhost:8082/v1/models",
            vec![ho(200, &models_body(&["Alpha-Served"]))], // forever old
        );
        // shrink the poll window: 1ms interval, 30ms timeout
        let ctrl = Control::new(
            cfg,
            Box::new(cmd),
            Box::new(http),
            Box::new(FakeClock::default()),
            "501",
            (Duration::from_millis(1), Duration::from_millis(30)),
        );
        let err = ctrl.swap(&engine, "beta").unwrap_err().to_string();
        assert!(err.contains("did not announce within"), "{err}");
        // the key file was written before the wait began
        let key = std::fs::read_to_string(dir.0.join("current-key")).unwrap();
        assert_eq!(key.trim(), "beta");
    }

    #[test]
    fn swap_on_a_plain_api_engine_errors() {
        let (mut cfg, mut engine, _dir) = swap_fixture("swap-no-registry");
        engine.models = ModelSource::Api("/v1/models".into());
        cfg.engines = vec![engine.clone()];
        let (cmd, _log) = FakeCmd::new();
        let ctrl = controller(cfg, cmd, FakeHttp::new().0, FakeClock::default());
        let err = ctrl.swap(&engine, "beta").unwrap_err().to_string();
        assert!(err.contains("swap needs a registry source"), "{err}");
    }

    // ── load / unload ─────────────────────────────────────────────────────

    #[test]
    fn load_prefers_the_router_shape() {
        let (cfg, engine, _dir) = swap_fixture("load");
        let (cmd, _log) = FakeCmd::new();
        let (mut http, hlog) = FakeHttp::new();
        http.rule(
            "POST http://localhost:8082/models/load",
            vec![ho(200, r#"{"status":"ok"}"#)],
        );
        let ctrl = controller(cfg, cmd, http, FakeClock::default());
        ctrl.load_model(&engine, "some-model").unwrap();
        // exactly one attempt — the router answered
        assert_eq!(hlog.lock().unwrap().len(), 1);
    }

    #[test]
    fn load_falls_back_to_the_omlx_shape() {
        let (cfg, engine, _dir) = swap_fixture("load-fallback");
        let (cmd, _log) = FakeCmd::new();
        let (mut http, hlog) = FakeHttp::new();
        http.rule(
            "POST http://localhost:8082/models/load",
            vec![ho(404, "not found")],
        );
        http.rule(
            "POST http://localhost:8082/v1/models/some-model/load",
            vec![ho(200, r#"{"status":"ok"}"#)],
        );
        let ctrl = controller(cfg, cmd, http, FakeClock::default());
        ctrl.load_model(&engine, "some-model").unwrap();
        let calls = hlog.lock().unwrap().clone();
        assert_eq!(calls.len(), 2);
        assert!(calls[0].starts_with("POST http://localhost:8082/models/load"));
        assert!(calls[1].starts_with("POST http://localhost:8082/v1/models/some-model/load"));
    }

    #[test]
    fn load_reports_both_shapes_when_both_fail() {
        let (cfg, engine, _dir) = swap_fixture("load-fail");
        let (cmd, _log) = FakeCmd::new();
        let (mut http, _hlog) = FakeHttp::new();
        http.rule(
            "POST http://localhost:8082/models/load",
            vec![ho(404, "nope")],
        );
        http.rule(
            "POST http://localhost:8082/v1/models/some-model/load",
            vec![ho(400, "bad model")],
        );
        let ctrl = controller(cfg, cmd, http, FakeClock::default());
        let err = ctrl
            .load_model(&engine, "some-model")
            .unwrap_err()
            .to_string();
        assert!(err.contains("router 404"), "{err}");
        assert!(err.contains("omlx 400"), "{err}");
    }

    #[test]
    fn load_honours_a_configured_state_endpoint() {
        // The tools plane's rule applied to states: an explicit `state` block
        // wins over the auto probing — one POST to the configured path, {model}
        // expanded in path and body, no router/oMLX attempts.
        let (mut cfg, mut engine, _dir) = swap_fixture("load-configured");
        engine.state = Some(crate::config::StateConfig {
            status_path: "/v1/models/status".into(),
            load: Some(crate::config::StateEndpoint {
                path: "/internal/warm/{model}".into(),
                body: Some(json!({ "model": "{model}" })),
            }),
            unload: None,
        });
        cfg.engines = vec![engine.clone()];
        let (cmd, _log) = FakeCmd::new();
        let (mut http, hlog) = FakeHttp::new();
        http.rule(
            "POST http://localhost:8082/internal/warm/some-model",
            vec![ho(200, "{}")],
        );
        let ctrl = controller(cfg, cmd, http, FakeClock::default());
        ctrl.load_model(&engine, "some-model").unwrap();
        let calls = hlog.lock().unwrap().clone();
        assert_eq!(calls.len(), 1);
        assert_eq!(
            calls[0],
            "POST http://localhost:8082/internal/warm/some-model {\"model\":\"some-model\"}"
        );
    }

    #[test]
    fn a_systemd_engine_runs_systemctl() {
        // The adapter: the verbs are idempotent — no bootstrap/kickstart
        // dance, the manager loads the unit.
        let (mut cfg, mut engine, _dir) = swap_fixture("systemd");
        engine.service = crate::config::Service {
            launchd: None,
            systemd: Some("llama-server".into()),
        };
        cfg.engines = vec![engine.clone()];
        let (cmd, log) = FakeCmd::new();
        let ctrl = controller(cfg, cmd, FakeHttp::new().0, FakeClock::default());
        ctrl.start(&engine).unwrap();
        ctrl.stop(&engine).unwrap();
        ctrl.restart(&engine).unwrap();
        assert_eq!(
            log.lock().unwrap().clone(),
            vec![
                "systemctl --user start llama-server".to_string(),
                "systemctl --user stop llama-server".to_string(),
                "systemctl --user restart llama-server".to_string(),
            ]
        );
    }

    #[test]
    fn a_failed_systemctl_verb_surfaces_the_stderr() {
        let (mut cfg, mut engine, _dir) = swap_fixture("systemd-fail");
        engine.service = crate::config::Service {
            launchd: None,
            systemd: Some("llama-server".into()),
        };
        cfg.engines = vec![engine.clone()];
        let (mut cmd, _log) = FakeCmd::new();
        cmd.rule("systemctl --user start llama-server", 1);
        let ctrl = controller(cfg, cmd, FakeHttp::new().0, FakeClock::default());
        let err = ctrl.start(&engine).unwrap_err().to_string();
        assert!(
            err.contains("systemctl --user start llama-server failed (1)"),
            "{err}"
        );
        assert!(
            err.contains("stderr for: systemctl --user start llama-server"),
            "{err}"
        );
    }

    #[test]
    fn both_labels_declare_the_platforms_manager() {
        // A migration window: both labels on one engine. The host platform's
        // manager wins; one label is honored on any host.
        let (_cfg, engine, _dir) = swap_fixture("both");
        let mut engine = engine;
        engine.service.systemd = Some("llama-server".into());
        let mac = Control::manager_preferring(&engine, true).unwrap();
        let lin = Control::manager_preferring(&engine, false).unwrap();
        assert!(matches!(
            mac,
            Manager::Launchd(l) if l == "com.local.splash-server"
        ));
        assert!(matches!(lin, Manager::Systemd(u) if u == "llama-server"));
        // One label: that one, on any host.
        engine.service.launchd = None;
        let mac = Control::manager_preferring(&engine, true).unwrap();
        assert!(matches!(mac, Manager::Systemd(_)));
        engine.service.systemd = None;
        engine.service.launchd = Some("com.local.splash-server".into());
        let lin = Control::manager_preferring(&engine, false).unwrap();
        assert!(matches!(lin, Manager::Launchd(_)));
    }

    #[test]
    fn swap_restarts_through_systemd() {
        // The swap sequence is manager-agnostic — key file → restart →
        // post_swap → wait for the announcement. On a systemd engine the
        // restart is a verb, not a kickstart.
        let (mut cfg, mut engine, dir) = swap_fixture("swap-systemd");
        engine.service = crate::config::Service {
            launchd: None,
            systemd: Some("llama-server".into()),
        };
        cfg.engines = vec![engine.clone()];
        let (cmd, cmd_log) = FakeCmd::new();
        let (mut http, _hlog) = FakeHttp::new();
        http.rule(
            "GET http://localhost:8082/v1/models",
            vec![ho(200, &models_body(&["Beta-Served"]))],
        );
        let ctrl = controller(cfg, cmd, http, FakeClock::default());
        ctrl.swap(&engine, "beta").unwrap();
        let key = std::fs::read_to_string(dir.0.join("current-key")).unwrap();
        assert_eq!(key.trim(), "beta");
        let calls = cmd_log.lock().unwrap().clone();
        assert_eq!(
            calls,
            vec![
                "systemctl --user restart llama-server".to_string(),
                "sh -c /bin/echo synced".to_string(),
            ]
        );
    }

    #[test]
    fn unload_falls_back_too() {
        let (cfg, engine, _dir) = swap_fixture("unload");
        let (cmd, _log) = FakeCmd::new();
        let (mut http, _hlog) = FakeHttp::new();
        http.rule(
            "POST http://localhost:8082/models/unload",
            vec![ho(404, "nope")],
        );
        http.rule(
            "POST http://localhost:8082/v1/models/some-model/unload",
            vec![ho(200, "{}")],
        );
        let ctrl = controller(cfg, cmd, http, FakeClock::default());
        ctrl.unload_model(&engine, "some-model").unwrap();
    }
}
