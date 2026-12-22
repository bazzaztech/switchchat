//! switchchat — one chat UI for every local inference engine.
//!
//! Single binary; subcommands `serve` / `tui` / `status` / `ctl`. The web UI is
//! embedded. See `docs/design.md` (the spec) and `TODO.md` (the session ledger).

// Config fields/methods for later phases (relay, web, control, tui) aren't all
// wired up yet — relaxed until they are, then tightened.
#![allow(dead_code)]

mod config;
mod engine;

#[cfg(test)]
mod mock;

use std::path::PathBuf;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (_command, config_path) = parse_args(&args);

    // 1.1 smoke: load config + list engines. The real subcommands —
    // serve / tui / status / ctl — land in 1.4, 2.x, and 4.x.
    let cfg = match config::Config::load(config_path.as_deref()) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("switchchat: {e}");
            std::process::exit(1);
        }
    };
    println!(
        "switchchat {} — {} engine(s)",
        env!("CARGO_PKG_VERSION"),
        cfg.engines.len()
    );
    for e in &cfg.engines {
        let loc = if e.is_local() { "local" } else { "remote" };
        println!("  {:<8} {:<14} {:>5}  {}", e.short, e.name, e.port, loc);
    }
}

/// Minimal arg parse: an optional subcommand + `--config <path>` / `--config=<path>`.
fn parse_args(args: &[String]) -> (Option<String>, Option<PathBuf>) {
    let mut command: Option<String> = None;
    let mut config_path: Option<PathBuf> = None;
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
            s if !s.starts_with('-') && command.is_none() => {
                command = Some(s.to_string());
            }
            _ => {}
        }
        i += 1;
    }
    (command, config_path)
}
