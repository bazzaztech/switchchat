//! switchchat — one chat UI for every local inference engine.
//!
//! Single binary; subcommands `serve` / `tui` / `status` / `ctl`. The web UI is
//! embedded. See `docs/design.md` (the spec) and `TODO.md` (the session ledger).

// Config fields/methods for later phases (relay, web, control, tui) aren't all
// wired up yet — relaxed until they are, then tightened.
#![allow(dead_code)]

mod catalog;
mod config;
mod engine;
#[cfg(test)]
mod mock;
mod relay;
mod server;

use std::path::PathBuf;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (command, config_path, json) = parse_args(&args);

    let cfg = match config::Config::load(config_path.as_deref()) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("switchchat: {e}");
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
            eprintln!("usage: switchchat [status|serve] [--json] [--config <path>]");
            std::process::exit(2);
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

/// Minimal arg parse: an optional subcommand + `--config <path>` + `--json`.
fn parse_args(args: &[String]) -> (Option<String>, Option<PathBuf>, bool) {
    let mut command: Option<String> = None;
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
            _ => {}
        }
        i += 1;
    }
    (command, config_path, json)
}
