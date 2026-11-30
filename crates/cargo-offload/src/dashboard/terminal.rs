//! The full-screen loop of `cargo offload tui`.
//!
//! The loop reads the state files and redraws every
//! [`REDRAW_INTERVAL`](offload_core::limits::REDRAW_INTERVAL) (D-050). A key
//! redraws at once. The terminal returns to its normal state on every exit:
//! a guard restores it when the loop returns or unwinds, and a panic hook
//! restores it before the panic message prints, so the message stays
//! visible.

use std::{
    error::Error,
    fmt::{self, Display, Formatter},
    io::{self, IsTerminal, Write},
    panic,
    path::Path,
    time::Instant,
};

use offload_core::limits::REDRAW_INTERVAL;
use ratatui::{
    Terminal,
    backend::CrosstermBackend,
    crossterm::{
        cursor::Show,
        event::{self, Event},
        execute,
        terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
    },
};

use super::{
    app::{Action, App, Flow, ViewEvent},
    calls::{ProcFs, now_millis, read_calls},
    ui,
};
use crate::local_state::{LocalStateError, runtime_dir};

/// Shows the calls of this machine until the user quits.
pub fn show() -> Result<(), DashboardError> {
    if !io::stdout().is_terminal() {
        return Err(DashboardError::NoTerminal);
    }
    let (dir, _) = runtime_dir().map_err(DashboardError::RuntimeDir)?;
    install_restore_hook(io::stdout);
    enable_raw_mode().map_err(DashboardError::Terminal)?;
    let restore = RestoreOnDrop;
    execute!(io::stdout(), EnterAlternateScreen).map_err(DashboardError::Terminal)?;
    let mut terminal =
        Terminal::new(CrosstermBackend::new(io::stdout())).map_err(DashboardError::Terminal)?;
    terminal.hide_cursor().map_err(DashboardError::Terminal)?;
    let result = event_loop(&mut terminal, &dir);
    drop(restore);
    result
}

fn event_loop(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    dir: &Path,
) -> Result<(), DashboardError> {
    let mut app = App::new(now_millis());
    loop {
        let now = now_millis();
        let calls = read_calls(dir, now, &ProcFs).map_err(DashboardError::Read)?;
        app.apply(ViewEvent::Refresh { calls, now });
        let deadline = Instant::now() + REDRAW_INTERVAL;
        loop {
            terminal
                .draw(|frame| ui::draw(frame, &app))
                .map_err(DashboardError::Terminal)?;
            let Some(wait) = deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            // The poll is also the clock: it returns at the deadline, or at
            // once when a key or a resize arrives.
            if !event::poll(wait).map_err(DashboardError::Terminal)? {
                break;
            }
            let Event::Key(key) = event::read().map_err(DashboardError::Terminal)? else {
                continue;
            };
            let area = terminal.size().map_err(DashboardError::Terminal)?.into();
            let Some(action) = Action::of_key(key, ui::output_page(area, &app)) else {
                continue;
            };
            if app.apply(ViewEvent::Action(action)) == Flow::Quit {
                return Ok(());
            }
        }
    }
}

/// Leaves raw mode and the alternate screen, and shows the cursor. Each
/// step runs also when an earlier one fails.
fn restore(output: &mut impl Write) {
    let _ = disable_raw_mode();
    let _ = execute!(output, LeaveAlternateScreen, Show);
}

/// Restores the terminal when the loop returns or unwinds.
struct RestoreOnDrop;

impl Drop for RestoreOnDrop {
    fn drop(&mut self) {
        restore(&mut io::stdout());
    }
}

/// A panic restores the terminal on `output` before the panic message
/// prints; otherwise the message would go to the alternate screen, which
/// the restore then clears.
fn install_restore_hook<W: Write>(output: impl Fn() -> W + Send + Sync + 'static) {
    let previous = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        restore(&mut output());
        previous(info);
    }));
}

/// `cargo offload tui` cannot run.
#[derive(Debug)]
pub enum DashboardError {
    /// Standard output is not a terminal.
    NoTerminal,
    /// The runtime folder of the state files is not usable.
    RuntimeDir(LocalStateError),
    /// The state files cannot be listed or read.
    Read(io::Error),
    /// The terminal failed.
    Terminal(io::Error),
}

impl Display for DashboardError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoTerminal => {
                f.write_str("`cargo offload tui` needs a terminal on standard output")
            }
            Self::RuntimeDir(error) => error.fmt(f),
            Self::Read(_) => f.write_str("cannot read the state files of the calls"),
            Self::Terminal(_) => f.write_str("the terminal failed"),
        }
    }
}

impl Error for DashboardError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::NoTerminal => None,
            Self::RuntimeDir(error) => error.source(),
            Self::Read(error) | Self::Terminal(error) => Some(error),
        }
    }
}

#[cfg(test)]
#[path = "terminal_tests.rs"]
mod tests;
