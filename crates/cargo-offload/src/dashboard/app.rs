//! The view state of the dashboard: the calls of the last read, the
//! selected call, and the scroll position of its output. It does no I/O,
//! so a recorded sequence of [`ViewEvent`]s replays it.

use offload_core::dashboard::{CallProcess, CallState, Direction, UnixMillis};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

/// What changes the view.
#[derive(Debug)]
pub(super) enum ViewEvent {
    /// A new read of the state files at `now`.
    Refresh {
        calls: Vec<CallState>,
        now: UnixMillis,
    },
    /// A key of the user.
    Action(Action),
}

/// What a key asks for. The keys are those of `mbx tui`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Action {
    Quit,
    /// The call below the selected one.
    Next,
    /// The call above the selected one.
    Previous,
    /// Older output, by `page` lines.
    Older {
        page: usize,
    },
    /// Newer output, by `page` lines.
    Newer {
        page: usize,
    },
    /// Follow the latest output.
    Latest,
}

impl Action {
    /// The action of `key`, with `page` lines of output on the screen.
    pub(super) fn of_key(key: KeyEvent, page: usize) -> Option<Self> {
        if key.kind == KeyEventKind::Release {
            return None;
        }
        Some(match key.code {
            KeyCode::Char('q') | KeyCode::Esc => Self::Quit,
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => Self::Quit,
            KeyCode::Char('j') | KeyCode::Down => Self::Next,
            KeyCode::Char('k') | KeyCode::Up => Self::Previous,
            KeyCode::PageUp => Self::Older { page },
            KeyCode::PageDown => Self::Newer { page },
            KeyCode::End => Self::Latest,
            _ => return None,
        })
    }
}

/// Whether the dashboard goes on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Flow {
    Continue,
    Quit,
}

/// The view state.
#[derive(Debug)]
pub(super) struct App {
    calls: Vec<CallState>,
    /// The selected call, by its process, so a new read keeps it.
    selected: Option<CallProcess>,
    /// Lines of output above the latest one; 0 follows the output.
    scroll: usize,
    now: UnixMillis,
}

impl App {
    pub(super) fn new(now: UnixMillis) -> Self {
        Self {
            calls: Vec::new(),
            selected: None,
            scroll: 0,
            now,
        }
    }

    pub(super) fn apply(&mut self, event: ViewEvent) -> Flow {
        match event {
            ViewEvent::Refresh { calls, now } => self.refresh(calls, now),
            ViewEvent::Action(Action::Quit) => return Flow::Quit,
            ViewEvent::Action(Action::Next) => self.select_offset(1),
            ViewEvent::Action(Action::Previous) => self.select_offset(-1),
            ViewEvent::Action(Action::Older { page }) => {
                let max = self
                    .selected_call()
                    .map_or(0, |call| call.output.len().saturating_sub(page.max(1)));
                self.scroll = self.scroll.saturating_add(page).min(max);
            }
            ViewEvent::Action(Action::Newer { page }) => {
                self.scroll = self.scroll.saturating_sub(page);
            }
            ViewEvent::Action(Action::Latest) => self.scroll = 0,
        }
        Flow::Continue
    }

    /// Takes a new read. The selection stays on its call while the call is
    /// listed; else the first call is selected.
    fn refresh(&mut self, calls: Vec<CallState>, now: UnixMillis) {
        self.calls = calls;
        self.now = now;
        let kept = self
            .selected
            .is_some_and(|selected| self.calls.iter().any(|call| call.process == selected));
        if !kept {
            self.selected = self.calls.first().map(|call| call.process);
            self.scroll = 0;
        }
    }

    fn select_offset(&mut self, offset: isize) {
        let Some(index) = self.selected_index() else {
            return;
        };
        let last = self.calls.len() - 1;
        let next = index.saturating_add_signed(offset).min(last);
        if next != index {
            self.selected = Some(self.calls[next].process);
            self.scroll = 0;
        }
    }

    pub(super) fn calls(&self) -> &[CallState] {
        &self.calls
    }

    pub(super) fn now(&self) -> UnixMillis {
        self.now
    }

    pub(super) fn scroll(&self) -> usize {
        self.scroll
    }

    pub(super) fn selected_index(&self) -> Option<usize> {
        let selected = self.selected?;
        self.calls.iter().position(|call| call.process == selected)
    }

    pub(super) fn selected_call(&self) -> Option<&CallState> {
        self.selected_index().map(|index| &self.calls[index])
    }

    /// The upload and the download speed of all running calls, in bytes
    /// per second. A transfer that reached its total moves no bytes.
    pub(super) fn speeds(&self) -> (u64, u64) {
        let mut speeds = (0_u64, 0_u64);
        for call in self.calls.iter().filter(|call| call.finished.is_none()) {
            let Some(transfer) = call.phase.transfer().filter(|transfer| transfer.is_open()) else {
                continue;
            };
            match call.phase.direction() {
                Some(Direction::Up) => speeds.0 = speeds.0.saturating_add(transfer.speed),
                Some(Direction::Down) => speeds.1 = speeds.1.saturating_add(transfer.speed),
                None => {}
            }
        }
        speeds
    }
}

#[cfg(test)]
#[path = "app_tests.rs"]
mod tests;
