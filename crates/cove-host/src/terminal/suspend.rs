//! Idle terminals on disk: a terminal with no app and no output for a while gives up its screen, which is written to
//! `<id>.snap` (0600) and loaded back on its next output or attach.
use std::path::Path;
use std::sync::Weak;
use std::time::Duration;

use cove_term::Screen;

use super::SCROLLBACK;
use super::registry::{Terminals, write_private};
use super::stream::Terminal;

/// How long a terminal with no app and no output keeps its screen in memory. `COVE_TERMINAL_IDLE_SECS` overrides it,
/// for checking the suspend by hand.
fn idle_after() -> Duration {
    std::env::var("COVE_TERMINAL_IDLE_SECS")
        .ok()
        .and_then(|s| s.parse().ok())
        .map_or(Duration::from_secs(5 * 60), Duration::from_secs)
}

/// Checks the terminals every half idle period (1 s to 60 s) until the registry is gone.
pub(super) fn sweep(terminals: Weak<Terminals>) {
    let idle = idle_after();
    let every = (idle / 2).clamp(Duration::from_secs(1), Duration::from_secs(60));
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(every);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            let Some(terminals) = terminals.upgrade() else {
                break;
            };
            let all = terminals.all();
            drop(terminals);
            tokio::task::spawn_blocking(move || {
                for terminal in all {
                    suspend_if_idle(&terminal, idle);
                }
            });
        }
    });
}

/// Writes the screen to disk and drops it, if the terminal has been idle for `idle`.
fn suspend_if_idle(terminal: &Terminal, idle: Duration) {
    let mut state = terminal.state();
    if state.closed
        || state.handed_over
        || state.screen.is_none()
        || state.has_clients()
        || state.quiet_since.elapsed() < idle
    {
        return;
    }
    let Some(screen) = state.screen.as_ref() else {
        return;
    };
    let bytes = cove_term::snapshot(screen);
    let shared = terminal.shared();
    let path = shared.snapshot_path(&terminal.id);
    if let Err(e) = write_private(&path, &bytes) {
        tracing::warn!(path = %path.display(), error = %e, "cannot write an idle terminal's screen; keeping it");
        return;
    }
    state.screen = None;
    state.on_disk = true;
    // The record holds the size the snapshot is laid out for.
    let record = state.record.clone();
    drop(state);
    shared.save(&record);
    tracing::debug!(terminal = %terminal.id, "idle terminal's screen moved to disk");
}

/// A screen `cols`×`rows` rebuilt from the snapshot at `path`. Its answers to queries in the snapshot are dropped:
/// the program had them already.
pub(super) fn load(path: &Path, cols: u16, rows: u16) -> std::io::Result<Screen> {
    let bytes = std::fs::read(path)?;
    let mut screen = Screen::new(cols, rows, SCROLLBACK);
    screen.feed(&bytes);
    let _ = screen.take_replies();
    Ok(screen)
}
