//! switchchat — one chat UI for every local inference engine.
//!
//! Skeleton entry point. The real subcommands — `serve`, `tui`, `status`,
//! `ctl` — are specified in `docs/design.md` and built out from there.

fn main() {
    println!(
        "switchchat {} — design phase; see docs/design.md",
        env!("CARGO_PKG_VERSION")
    );
}
