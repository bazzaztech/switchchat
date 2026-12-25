//! switchchat — one chat UI for every local inference engine.
//!
//! Single binary; subcommands `serve` / `tui` / `status` / `ctl`. The web UI is
//! embedded. See `docs/design.md` (the spec) and `TODO.md` (the session ledger).

// Config fields/methods for later phases (relay, web, control, tui) aren't all
// wired up yet — relaxed until they are, then tightened.
#![allow(dead_code)]

mod catalog;
mod config;
mod control;
mod engine;
#[cfg(test)]
mod mock;
mod relay;
mod server;
mod tools;
mod tui;

use std::path::PathBuf;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (command, rest, config_path, json) = parse_args(&args);

    let cfg = match config::Config::load(config_path.as_deref()) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("switchchat: {e}");
            // No explicit path and no env override: nothing was pointed at a
            // file that failed — no config exists anywhere. Say where one is
            // expected instead of leaking a bare IO error (under launchd
            // KeepAlive that error is a respawn loop in a log nobody reads).
            if config_path.is_none() && std::env::var("SWITCHCHAT_CONFIG").is_err() {
                eprintln!("\nno engines.json found — looked in:");
                for p in config::Config::candidate_paths(None) {
                    eprintln!("  · {}", p.display());
                }
                eprintln!(
                    "\nstart with the bundled example (one engine is enough):\n\
                     \x20 mkdir -p ~/.config/switchchat && \
                     cp /path/to/switchchat/engines.json ~/.config/switchchat/engines.json\n\
                     then edit it — the schema is documented in docs/design.md §3."
                );
            }
            std::process::exit(1);
        }
    };

    // No command → status (the sensible default). serve / tui / ctl as they land.
    match command.as_deref() {
        Some("serve") => {
            server::serve(&cfg).unwrap_or_else(|e| {
                eprintln!("switchchat: {e}");
                std::process::exit(1);
            });
        }
        Some("ctl") => run_ctl(&cfg, &rest),
        Some("tui") => {
            if let Err(e) = tui::run(&cfg) {
                eprintln!("switchchat tui: {e}");
            }
        }
        Some("status") | None => {
            let catalog = catalog::Catalog::build(&cfg);
            if json {
                println!("{}", catalog.to_json());
            } else {
                print_status(&catalog);
            }
        }
        Some(other) => {
            eprintln!("switchchat: unknown command '{other}'");
            eprintln!("usage: switchchat [status|serve|ctl] [--json] [--config <path>]");
            std::process::exit(2);
        }
    }
}

/// `switchchat ctl <op> <engine> [model-or-key]` — the control seam's CLI
/// face (design.md §2.3). Same module the v2 endpoints and the TUI read.
fn run_ctl(cfg: &config::Config, rest: &[String]) {
    use control::Controller as _;
    let usage = || {
        eprintln!(
            "usage: switchchat ctl <start|stop|restart|swap|load|unload> <engine> [model-or-key]"
        );
        std::process::exit(2);
    };
    let Some(op) = rest.first() else { usage() };
    let Some(name) = rest.get(1) else { usage() };
    let engine = cfg
        .engines
        .iter()
        .find(|e| e.name.eq_ignore_ascii_case(name))
        .unwrap_or_else(|| {
            eprintln!("switchchat: unknown engine '{name}'");
            std::process::exit(2);
        });

    let ctrl = control::Control::live(cfg.clone());
    let started = std::time::Instant::now();
    let result = match op.as_str() {
        "start" => ctrl.start(engine),
        "stop" => ctrl.stop(engine),
        "restart" => ctrl.restart(engine),
        "swap" => {
            // no key → the registry's default
            let key = match rest.get(2) {
                Some(k) => k.clone(),
                None => match control::default_swap_key(engine) {
                    Some(k) => k,
                    None => {
                        eprintln!("switchchat: swap needs a key (or a registry default)");
                        std::process::exit(2);
                    }
                },
            };
            ctrl.swap(engine, &key)
        }
        "load" | "unload" => {
            let Some(model) = rest.get(2) else { usage() };
            if op == "load" {
                ctrl.load_model(engine, model)
            } else {
                ctrl.unload_model(engine, model)
            }
        }
        other => {
            eprintln!("switchchat: unknown ctl op '{other}'");
            usage()
        }
    };

    match result {
        Ok(()) => {
            let elapsed = started.elapsed().as_secs();
            let when = if elapsed >= 2 {
                format!("  ({elapsed}s)")
            } else {
                String::new()
            };
            println!("switchchat: {op} {} ✓{when}", engine.name);
        }
        Err(e) => {
            eprintln!("switchchat: {op} {}: {e}", engine.name);
            std::process::exit(1);
        }
    }
}

/// Human-readable status: one line per engine + its models with state dots.
fn print_status(catalog: &catalog::Catalog) {
    for e in &catalog.engines {
        let edot = if e.up { "●" } else { "○" };
        let loc = if e.local { "local" } else { "remote" };
        let summary = if e.up {
            format!("{} model(s)", e.models.len())
        } else {
            "down".to_string()
        };
        println!("{edot} {:<14} :{}  {loc}  ({summary})", e.name, e.port);
        for m in &e.models {
            let mdot = if m.state.active() { "●" } else { "○" };
            println!("    {mdot} {:<46} {:?}", m.id, m.state);
        }
    }
}

/// Minimal arg parse: an optional subcommand + trailing positionals +
/// `--config <path>` + `--json`.
fn parse_args(args: &[String]) -> (Option<String>, Vec<String>, Option<PathBuf>, bool) {
    let mut command: Option<String> = None;
    let mut rest: Vec<String> = Vec::new();
    let mut config_path: Option<PathBuf> = None;
    let mut json = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--config" => {
                if let Some(next) = args.get(i + 1) {
                    config_path = Some(PathBuf::from(next));
                    i += 1;
                }
            }
            s if s.starts_with("--config=") => {
                config_path = Some(PathBuf::from(&s["--config=".len()..]));
            }
            "--json" => json = true,
            s if !s.starts_with('-') && command.is_none() => {
                command = Some(s.to_string());
            }
            s if !s.starts_with('-') => {
                rest.push(s.to_string());
            }
            _ => {}
        }
        i += 1;
    }
    (command, rest, config_path, json)
}
