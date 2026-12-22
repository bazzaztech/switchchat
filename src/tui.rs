//! The TUI cockpit (design.md §2.4) — `switchchat tui`.
//!
//! The same [`Controller`] seam the web endpoints and `ctl` drive, with a
//! ratatui face: engine list with live dots, lifecycle ops, model
//! load/unload, and the Splash swap — all from a terminal a *human* drives,
//! which is exactly where you want to be when experimenting with swaps
//! (the web UI you chat through might be the thing being restarted).
//!
//! Architecture:
//!
//! - a **poller thread** rebuilds the [`Catalog`] every 2s and ships it over
//!   a channel (same probe the web picker uses — dots stay live);
//! - the **event loop** polls crossterm at 250ms, drains both channels,
//!   redraws;
//! - each **op** (start/stop/restart/load/unload/swap) runs on its own
//!   thread through `Control::live` and reports back with its elapsed
//!   time — one op at a time (`busy`), because a swap that restarts an
//!   engine while a load talks to it is a race nobody asked for.
//!
//! Testability: everything except the terminal itself is a pure function of
//! state — `rows`, `handle_key`, `dispatch`, `run_op`'s message shaping —
//! and `ui()` renders into ratatui's `TestBackend`. No TTY required.

use std::collections::VecDeque;
use std::io::IsTerminal;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

use ratatui::{
    Frame, Terminal,
    backend::CrosstermBackend,
    crossterm::{
        cursor,
        event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers},
        execute,
        terminal::{self, EnterAlternateScreen, LeaveAlternateScreen},
    },
    layout::{Constraint, Layout},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, List, ListItem, ListState, Paragraph},
};

use crate::catalog::{Catalog, EngineCatalog};
use crate::config::{Config, Engine, Result};
use crate::control::{Control, Controller};
use crate::engine::ModelState;

// ── state ─────────────────────────────────────────────────────────────────

/// One visible row: an engine header, or a model under it.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Row {
    Engine(usize),
    Model(usize, usize),
}

/// Flatten engines + models into the cursor's address space.
fn rows(engines: &[EngineCatalog]) -> Vec<Row> {
    let mut v = Vec::new();
    for (i, e) in engines.iter().enumerate() {
        v.push(Row::Engine(i));
        for j in 0..e.models.len() {
            v.push(Row::Model(i, j));
        }
    }
    v
}

struct Busy {
    label: String,
    since: Instant,
}

struct App {
    engines: Vec<EngineCatalog>,
    cursor: usize,
    log: VecDeque<String>,
    busy: Option<Busy>,
    quit: bool,
}

const LOG_CAP: usize = 200;
const LOG_PANE_LINES: usize = 7;
const POLL_INTERVAL: Duration = Duration::from_secs(2);

impl App {
    fn new(engines: Vec<EngineCatalog>) -> App {
        App {
            engines,
            cursor: 0,
            log: VecDeque::new(),
            busy: None,
            quit: false,
        }
    }

    fn note(&mut self, line: String) {
        self.log.push_back(line);
        while self.log.len() > LOG_CAP {
            self.log.pop_front();
        }
    }

    fn clamp(&mut self) {
        let n = rows(&self.engines).len();
        if self.cursor >= n {
            self.cursor = n.saturating_sub(1);
        }
    }
}

// ── ops ───────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq)]
enum OpKind {
    Start,
    Stop,
    Restart,
    Load,
    Unload,
    Swap,
}

struct Op {
    kind: OpKind,
    engine_idx: usize,
    model_idx: Option<usize>,
    label: String,
}

struct OpDone {
    msg: String,
    elapsed: Duration,
}

/// Key → op, against the current cursor row. `l`/`u`/`w` need a model row;
/// `w` additionally needs a registry key (swap candidates come from the
/// Splash registry — design.md §5.1).
fn handle_key(app: &mut App, key: KeyEvent) -> Option<Op> {
    match key.code {
        KeyCode::Char('j') | KeyCode::Down => {
            app.cursor += 1;
            app.clamp();
            None
        }
        KeyCode::Char('k') | KeyCode::Up => {
            app.cursor = app.cursor.saturating_sub(1);
            None
        }
        KeyCode::Char('q') | KeyCode::Esc => {
            app.quit = true;
            None
        }
        KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            app.quit = true;
            None
        }
        KeyCode::Char(c) if matches!(c, 's' | 'x' | 'r' | 'l' | 'u' | 'w') => {
            if app.busy.is_some() {
                app.note("busy — one operation at a time".to_string());
                return None;
            }
            dispatch(app, c)
        }
        _ => None,
    }
}

fn dispatch(app: &mut App, c: char) -> Option<Op> {
    let all = rows(&app.engines);
    let row = *all.get(app.cursor)?;
    let (ei, mi) = match row {
        Row::Engine(i) => (i, None),
        Row::Model(i, j) => (i, Some(j)),
    };
    let eng = app.engines.get(ei)?;
    let name = eng.name.clone();
    let model = mi.and_then(|j| eng.models.get(j)).map(|m| m.id.clone());
    let reg = mi
        .and_then(|j| eng.models.get(j))
        .and_then(|m| m.registry_key.clone());

    let (kind, label) = match c {
        's' => (OpKind::Start, format!("start {name}")),
        'x' => (OpKind::Stop, format!("stop {name}")),
        'r' => (OpKind::Restart, format!("restart {name}")),
        'l' | 'u' | 'w' if model.is_none() => {
            app.note("pick a model row first (j/k)".to_string());
            return None;
        }
        'l' => {
            let m = model.as_ref().unwrap();
            (OpKind::Load, format!("load {name} · {m}"))
        }
        'u' => {
            let m = model.as_ref().unwrap();
            (OpKind::Unload, format!("unload {name} · {m}"))
        }
        'w' => {
            let m = model.as_ref().unwrap();
            if reg.is_none() {
                app.note(
                    "no registry key — swap candidates come from the Splash registry".to_string(),
                );
                return None;
            }
            (OpKind::Swap, format!("swap {name} → {m}"))
        }
        _ => return None,
    };
    Some(Op {
        kind,
        engine_idx: ei,
        model_idx: mi,
        label,
    })
}

fn spawn_op(op: Op, engines: Vec<EngineCatalog>, cfg: Config, tx: Sender<OpDone>) {
    thread::spawn(move || {
        let since = Instant::now();
        let msg = run_op(&op, &engines, &cfg);
        let _ = tx.send(OpDone {
            msg,
            elapsed: since.elapsed(),
        });
    });
}

/// Resolve indices → config `Engine`, drive the [`Controller`], shape the
/// log line. Split out from [`spawn_op`] so the message contract is
/// testable without threads.
fn run_op(op: &Op, engines: &[EngineCatalog], cfg: &Config) -> String {
    let cat = match engines.get(op.engine_idx) {
        Some(c) => c,
        None => return format!("{} — engine vanished from the catalog", op.label),
    };
    let eng: &Engine = match cfg.engines.iter().find(|e| e.name == cat.name) {
        Some(e) => e,
        None => return format!("{} — no config entry for {}", op.label, cat.name),
    };
    let ctrl = Control::live(cfg.clone());
    let model = op.model_idx.and_then(|j| {
        cat.models
            .get(j)
            .map(|m| (m.id.clone(), m.registry_key.clone()))
    });

    let res = match op.kind {
        OpKind::Start => ctrl.start(eng),
        OpKind::Stop => ctrl.stop(eng),
        OpKind::Restart => ctrl.restart(eng),
        OpKind::Swap => match model.and_then(|(_, k)| k) {
            Some(k) => ctrl.swap(eng, &k),
            None => Err("no registry key — swap candidates come from the Splash registry".into()),
        },
        OpKind::Load | OpKind::Unload => match model.map(|(id, _)| id) {
            Some(id) => {
                if op.kind == OpKind::Load {
                    ctrl.load_model(eng, &id)
                } else {
                    ctrl.unload_model(eng, &id)
                }
            }
            None => Err("no model row selected".into()),
        },
    };
    match res {
        Ok(()) => format!("{} ✓", op.label),
        Err(e) => format!("{} — {}", op.label, e),
    }
}

// ── rendering ─────────────────────────────────────────────────────────────

fn state_glyph(state: &ModelState) -> (&'static str, Color) {
    // Color is the family (in memory vs not — design.md's three green
    // states); the shape carries the flavor (serving vs router-loaded vs
    // oMLX-cached). Resident was orange once — an "evictable" warning in
    // the color channel, right at the moment oMLX was answering — but
    // oMLX's status has no serving flag, and the web picker counts
    // resident as active. Green, like the design always said.
    match state {
        ModelState::Served => ("●", Color::Green),
        ModelState::Loaded => ("◐", Color::Green),
        ModelState::Resident => ("◑", Color::Green),
        ModelState::Cold => ("○", Color::DarkGray),
        ModelState::Registry => ("○", Color::DarkGray),
    }
}

fn state_label(state: &ModelState) -> &'static str {
    match state {
        ModelState::Served => "served",
        ModelState::Loaded => "loaded",
        ModelState::Resident => "resident",
        ModelState::Cold => "cold",
        ModelState::Registry => "registry",
    }
}

fn ui(f: &mut Frame<'_>, app: &App) {
    let [head, list_area, log_area, help_area] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(4),
        Constraint::Length(LOG_PANE_LINES as u16 + 2),
        Constraint::Length(6),
    ])
    .areas(f.area());

    // Header: title + what's happening right now.
    let status = match &app.busy {
        Some(b) => format!("   ⏳ {}… {}s", b.label, b.since.elapsed().as_secs()),
        None => String::new(),
    };
    f.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(
                " switchchat ",
                Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!("cockpit{status}"), Style::new().fg(Color::DarkGray)),
        ])),
        head,
    );

    // Engine list.
    let all = rows(&app.engines);
    let items: Vec<ListItem> = all
        .iter()
        .map(|row| match row {
            Row::Engine(ei) => {
                let e = &app.engines[*ei];
                let (glyph, color) = if e.up {
                    ("●", Color::Green)
                } else {
                    ("○", Color::DarkGray)
                };
                ListItem::new(Line::from(vec![
                    Span::styled(format!("{glyph} "), Style::new().fg(color)),
                    Span::styled(
                        format!("{:<10}", e.short),
                        Style::new().add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(format!(":{}  ", e.port), Style::new().fg(Color::DarkGray)),
                    Span::styled(if e.up { "up" } else { "down" }, Style::new().fg(color)),
                ]))
            }
            Row::Model(ei, mi) => {
                let m = &app.engines[*ei].models[*mi];
                let (glyph, color) = state_glyph(&m.state);
                ListItem::new(Line::from(vec![
                    Span::styled("  ", Style::new()),
                    Span::styled(format!("{glyph} "), Style::new().fg(color)),
                    Span::styled(m.id.clone(), Style::new()),
                    Span::styled(
                        format!("  {}", state_label(&m.state)),
                        Style::new().fg(Color::DarkGray),
                    ),
                ]))
            }
        })
        .collect();

    let mut state = ListState::default();
    state.select(Some(app.cursor.min(items.len().saturating_sub(1))));
    f.render_stateful_widget(
        List::new(items)
            .block(Block::default().borders(Borders::ALL).title(" engines "))
            .highlight_style(Style::new().bg(Color::DarkGray))
            .highlight_symbol("▶ "),
        list_area,
        &mut state,
    );

    // Log pane: the tail of the notebook.
    let tail: Vec<Line> = app
        .log
        .iter()
        .rev()
        .take(LOG_PANE_LINES)
        .rev()
        .map(|l| Line::from(l.clone()))
        .collect();
    f.render_widget(
        Paragraph::new(tail).block(Block::default().borders(Borders::ALL).title(" log ")),
        log_area,
    );

    // Keymap + state legend — the glyphs aren't self-explanatory, and
    // exit gets its own line: if you have to ask how home works, the
    // UI is lying about itself.
    let dim = Style::new().fg(Color::DarkGray);
    f.render_widget(
        Paragraph::new(vec![
            Line::from(Span::styled(
                " j/k or ↑/↓ move · s start · x stop · r restart",
                dim,
            )),
            Line::from(Span::styled(" l load · u unload · w swap (registry)", dim)),
            Line::from(Span::styled(" q / Esc quit", dim)),
            Line::from(vec![
                Span::styled(" ● ", Style::new().fg(Color::Green)),
                Span::styled("served · ", dim),
                Span::styled("◐ ", Style::new().fg(Color::Green)),
                Span::styled("loaded · ", dim),
                Span::styled("◑ ", Style::new().fg(Color::Green)),
                Span::styled("resident (oMLX cache) · ", dim),
                Span::styled("○ ", dim),
                Span::styled("cold / registry", dim),
            ]),
        ])
        .block(Block::default().borders(Borders::ALL).title(" keys ")),
        help_area,
    );
}

// ── entry point ───────────────────────────────────────────────────────────

fn spawn_poller(cfg: Config, tx: Sender<Catalog>) {
    thread::spawn(move || {
        loop {
            let cat = Catalog::build(&cfg);
            if tx.send(cat).is_err() {
                break; // the loop went away
            }
            thread::sleep(POLL_INTERVAL);
        }
    });
}

pub fn run(cfg: &Config) -> Result<()> {
    if !std::io::stderr().is_terminal() {
        eprintln!("switchchat tui needs a terminal");
        return Ok(());
    }

    terminal::enable_raw_mode()?;
    let mut stdout = std::io::stdout();
    execute!(stdout, EnterAlternateScreen, cursor::Hide)?;

    // Restore the terminal no matter how the loop ends.
    let result = run_inner(cfg.clone());

    terminal::disable_raw_mode()?;
    execute!(std::io::stdout(), LeaveAlternateScreen, cursor::Show)?;
    result
}

fn run_inner(cfg: Config) -> Result<()> {
    let mut term = Terminal::new(CrosstermBackend::new(std::io::stdout()))?;

    let (cat_tx, cat_rx) = mpsc::channel();
    let (op_tx, op_rx): (Sender<OpDone>, Receiver<OpDone>) = mpsc::channel();
    spawn_poller(cfg.clone(), cat_tx);

    let mut app = App::new(Vec::new());
    app.note("cockpit up — polling engines every 2s".to_string());

    loop {
        while let Ok(cat) = cat_rx.try_recv() {
            app.engines = cat.engines;
            app.clamp();
        }
        while let Ok(done) = op_rx.try_recv() {
            app.busy = None;
            app.note(format!("{}  ({}s)", done.msg, done.elapsed.as_secs()));
        }

        term.draw(|f| ui(f, &app))?;
        if app.quit {
            break;
        }

        if event::poll(Duration::from_millis(250))? {
            if let Event::Key(key) = event::read()? {
                if key.kind == KeyEventKind::Press {
                    if let Some(op) = handle_key(&mut app, key) {
                        app.note(format!("→ {}", op.label));
                        app.busy = Some(Busy {
                            label: op.label.clone(),
                            since: Instant::now(),
                        });
                        spawn_op(op, app.engines.clone(), cfg.clone(), op_tx.clone());
                    }
                }
            }
        }
    }
    Ok(())
}

// ── tests ─────────────────────────────────────────────────────────────────
//
// Everything but the TTY is a pure function of state: rows, key handling,
// op dispatch, message shaping — and ui() renders into ratatui's
// TestBackend, so the whole cockpit is verifiable without a terminal.

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;

    use crate::engine::ModelInfo;

    fn engines() -> Vec<EngineCatalog> {
        vec![
            EngineCatalog {
                name: "llama.cpp".into(),
                short: "llama".into(),
                host: "127.0.0.1".into(),
                port: 8080,
                up: true,
                local: true,
                models: vec![ModelInfo {
                    id: "Qwen3.8-27B".into(),
                    state: ModelState::Served,
                    registry_key: None,
                }],
            },
            EngineCatalog {
                name: "splash".into(),
                short: "splash".into(),
                host: "127.0.0.1".into(),
                port: 8082,
                up: false,
                local: true,
                models: vec![
                    ModelInfo {
                        id: "Qwen4-35B".into(),
                        state: ModelState::Registry,
                        registry_key: Some("qwen4".into()),
                    },
                    ModelInfo {
                        id: "Inkling".into(),
                        state: ModelState::Registry,
                        registry_key: Some("inkling".into()),
                    },
                ],
            },
        ]
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn render_string(app: &App) -> String {
        let mut term = Terminal::new(TestBackend::new(100, 30)).unwrap();
        term.draw(|f| ui(f, app)).unwrap();
        term.backend()
            .buffer()
            .content
            .iter()
            .map(|c| c.symbol())
            .collect()
    }

    #[test]
    fn rows_flatten_engines_and_models() {
        let r = rows(&engines());
        assert_eq!(
            r,
            vec![
                Row::Engine(0),
                Row::Model(0, 0),
                Row::Engine(1),
                Row::Model(1, 0),
                Row::Model(1, 1),
            ]
        );
    }

    #[test]
    fn cursor_clamps_at_both_ends() {
        let mut app = App::new(engines());
        assert_eq!(app.cursor, 0);
        handle_key(&mut app, key(KeyCode::Char('k'))); // past the top
        assert_eq!(app.cursor, 0);
        // arrows move too — the binding and the legend agree
        handle_key(&mut app, key(KeyCode::Down));
        assert_eq!(app.cursor, 1);
        handle_key(&mut app, key(KeyCode::Up));
        assert_eq!(app.cursor, 0);
        for _ in 0..20 {
            handle_key(&mut app, key(KeyCode::Char('j')));
        }
        assert_eq!(app.cursor, 4); // 5 rows, clamped
        // A catalog shrink clamps the cursor back into range.
        app.engines.truncate(1);
        app.clamp();
        assert_eq!(app.cursor, 1); // engine + its one model
    }

    #[test]
    fn action_keys_map_to_ops() {
        let mut app = App::new(engines());
        // cursor 0 = engine row → start acts on the engine
        let op = handle_key(&mut app, key(KeyCode::Char('s'))).unwrap();
        assert_eq!(op.kind, OpKind::Start);
        assert_eq!(op.engine_idx, 0);
        assert_eq!(op.label, "start llama.cpp");

        // cursor 1 = model row → load/unload/swap
        handle_key(&mut app, key(KeyCode::Char('j')));
        let op = handle_key(&mut app, key(KeyCode::Char('l'))).unwrap();
        assert_eq!(op.kind, OpKind::Load);
        assert_eq!(op.model_idx, Some(0));
        assert!(op.label.contains("Qwen3.8-27B"));

        let op = handle_key(&mut app, key(KeyCode::Char('u'))).unwrap();
        assert_eq!(op.kind, OpKind::Unload);

        // busy swallows ops
        app.busy = Some(Busy {
            label: "x".into(),
            since: Instant::now(),
        });
        assert!(handle_key(&mut app, key(KeyCode::Char('r'))).is_none());
        app.busy = None;

        // swap on an engine row (no model) → nothing, with a hint
        handle_key(&mut app, key(KeyCode::Char('k')));
        assert!(handle_key(&mut app, key(KeyCode::Char('w'))).is_none());
        assert!(app.log.back().unwrap().contains("model row"));

        // swap on a registry model row → the op
        handle_key(&mut app, key(KeyCode::Char('j')));
        handle_key(&mut app, key(KeyCode::Char('j')));
        handle_key(&mut app, key(KeyCode::Char('j')));
        let op = handle_key(&mut app, key(KeyCode::Char('w'))).unwrap();
        assert_eq!(op.kind, OpKind::Swap);
        assert_eq!(op.engine_idx, 1);
        assert_eq!(op.model_idx, Some(0));
        assert!(op.label.contains("swap splash → Qwen4-35B"));
    }

    #[test]
    fn quit_keys() {
        let mut app = App::new(engines());
        handle_key(&mut app, key(KeyCode::Char('q')));
        assert!(app.quit);

        let mut app = App::new(engines());
        handle_key(&mut app, key(KeyCode::Esc));
        assert!(app.quit);

        let mut app = App::new(engines());
        handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
        );
        assert!(app.quit);
    }

    #[test]
    fn run_op_reports_vanished_engine() {
        // No threads, no launchd: an op pointing past the catalog is the
        // one failure path shapeable without a Controller fake.
        let cfg = Config::default();
        let op = Op {
            kind: OpKind::Start,
            engine_idx: 9,
            model_idx: None,
            label: "start ghost".into(),
        };
        assert!(run_op(&op, &engines(), &cfg).contains("vanished"));
    }

    #[test]
    fn render_shows_engines_states_and_keys() {
        let app = App::new(engines());
        let s = render_string(&app);
        assert!(s.contains("llama"), "engine short name");
        assert!(s.contains(":8080"), "port");
        assert!(s.contains("splash"), "second engine");
        assert!(s.contains("Qwen3.8-27B"), "model id");
        assert!(s.contains("served"), "state label");
        assert!(s.contains("swap"), "keymap mentions swap");
        assert!(s.contains("quit"), "keymap mentions quit");
        assert!(s.contains("oMLX"), "state legend explains ◑");
        assert!(s.contains("engines"), "list block title");
    }

    #[test]
    fn render_shows_busy_and_log() {
        let mut app = App::new(engines());
        app.busy = Some(Busy {
            label: "swap splash → Qwen4-35B".into(),
            since: Instant::now(),
        });
        app.note("→ swap splash → Qwen4-35B".into());
        let s = render_string(&app);
        assert!(s.contains("⏳"), "busy indicator in the header");
        assert!(s.contains("swap splash"), "log line visible");
    }
}
