//! The view state of the dashboard: the calls of the last read, the
//! selected call and whether the user pinned it, the scroll position of
//! its output, and the speed history. It does no I/O, so a recorded
//! sequence of [`ViewEvent`]s replays it.

use offload_core::dashboard::{CallProcess, CallState, Direction, UnixMillis};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use super::speed_history::SpeedHistory;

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
    /// Select the newest call, and follow the newest call from then on.
    Newest,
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
            KeyCode::Home => Self::Newest,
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

/// Where the output view of the selected call stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum OutputView {
    /// The view shows the latest lines, and new lines move it, as
    /// `tail -f` does.
    Follow,
    /// The view holds its first line, by its number since the start of the
    /// call ([`CallState::first_line`]), so new lines do not move it.
    Paused { top: u64 },
}

impl OutputView {
    /// The index in the output of `call` of the first line that a view of
    /// `height` lines shows. A held line that left the output gives the
    /// oldest line, and the view never ends above the latest page.
    pub(super) fn start(self, call: &CallState, height: usize) -> usize {
        let latest_page = call.output.len().saturating_sub(height);
        match self {
            Self::Follow => latest_page,
            Self::Paused { top } => usize::try_from(top.saturating_sub(call.first_line))
                .unwrap_or(usize::MAX)
                .min(latest_page),
        }
    }
}

/// The selected call, by its process so a new read keeps it, and how it
/// was chosen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Selection {
    /// The newest call by its start, if any: a new call takes the
    /// selection.
    Auto(Option<CallProcess>),
    /// The call that the user chose: a new call does not move it. A read
    /// without it returns the selection to auto.
    Pinned(CallProcess),
}

/// The view state.
#[derive(Debug)]
pub(super) struct App {
    calls: Vec<CallState>,
    selection: Selection,
    view: OutputView,
    now: UnixMillis,
    history: SpeedHistory,
}

impl App {
    pub(super) fn new(now: UnixMillis) -> Self {
        Self {
            calls: Vec::new(),
            selection: Selection::Auto(None),
            view: OutputView::Follow,
            now,
            history: SpeedHistory::default(),
        }
    }

    pub(super) fn apply(&mut self, event: ViewEvent) -> Flow {
        match event {
            ViewEvent::Refresh { calls, now } => self.refresh(calls, now),
            ViewEvent::Action(Action::Quit) => return Flow::Quit,
            ViewEvent::Action(Action::Next) => self.select_offset(1),
            ViewEvent::Action(Action::Previous) => self.select_offset(-1),
            ViewEvent::Action(Action::Older { page }) => self.older(page.max(1)),
            ViewEvent::Action(Action::Newer { page }) => self.newer(page.max(1)),
            ViewEvent::Action(Action::Latest) => self.view = OutputView::Follow,
            ViewEvent::Action(Action::Newest) => self.select_newest(),
        }
        Flow::Continue
    }

    /// Holds the view `page` lines above its first line. A view that shows
    /// all lines keeps following.
    fn older(&mut self, page: usize) {
        let Some(call) = self.selected_call() else {
            return;
        };
        let start = self.view.start(call, page);
        if start == 0 && self.view == OutputView::Follow {
            return;
        }
        let top = call.first_line + start.saturating_sub(page) as u64;
        self.view = OutputView::Paused { top };
    }

    /// Moves a held view `page` lines down; at the latest page, the view
    /// follows again.
    fn newer(&mut self, page: usize) {
        let Some(call) = self.selected_call() else {
            return;
        };
        let OutputView::Paused { .. } = self.view else {
            return;
        };
        let start = self.view.start(call, page) + page;
        self.view = if start >= call.output.len().saturating_sub(page) {
            OutputView::Follow
        } else {
            OutputView::Paused {
                top: call.first_line + start as u64,
            }
        };
    }

    /// Takes a new read: the running calls first, then the finished ones,
    /// each in the order of the read. A pinned call stays selected while
    /// it is listed; else the newest call is selected. Each read adds one
    /// sample of the total speeds to the history.
    fn refresh(&mut self, mut calls: Vec<CallState>, now: UnixMillis) {
        calls.sort_by_key(|call| call.finished.is_some());
        self.calls = calls;
        self.now = now;
        self.history.record(now, self.speeds());
        if !self.is_pinned() || self.selected_index().is_none() {
            self.select_newest();
        }
    }

    /// Selects the call with the latest start, the first listed of equal
    /// starts, in auto mode. A new selection follows its output.
    fn select_newest(&mut self) {
        let newest = self
            .calls
            .iter()
            .rev()
            .max_by_key(|call| call.started)
            .map(|call| call.process);
        self.select(Selection::Auto(newest));
    }

    /// Selects and pins the call `offset` places from the selected one,
    /// within the list.
    fn select_offset(&mut self, offset: isize) {
        let Some(index) = self.selected_index() else {
            return;
        };
        let last = self.calls.len() - 1;
        let next = index.saturating_add_signed(offset).min(last);
        self.select(Selection::Pinned(self.calls[next].process));
    }

    /// A selection of another call follows its output.
    fn select(&mut self, selection: Selection) {
        if self.selected() != selection.call() {
            self.view = OutputView::Follow;
        }
        self.selection = selection;
    }

    fn selected(&self) -> Option<CallProcess> {
        self.selection.call()
    }

    /// Whether the user chose the selected call; else it is the newest.
    pub(super) fn is_pinned(&self) -> bool {
        matches!(self.selection, Selection::Pinned(_))
    }

    pub(super) fn calls(&self) -> &[CallState] {
        &self.calls
    }

    pub(super) fn now(&self) -> UnixMillis {
        self.now
    }

    pub(super) fn view(&self) -> OutputView {
        self.view
    }

    pub(super) fn selected_index(&self) -> Option<usize> {
        let selected = self.selected()?;
        self.calls.iter().position(|call| call.process == selected)
    }

    pub(super) fn selected_call(&self) -> Option<&CallState> {
        self.selected_index().map(|index| &self.calls[index])
    }

    pub(super) fn history(&self) -> &SpeedHistory {
        &self.history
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

impl Selection {
    const fn call(self) -> Option<CallProcess> {
        match self {
            Self::Auto(call) => call,
            Self::Pinned(call) => Some(call),
        }
    }
}

#[cfg(test)]
#[path = "app_tests.rs"]
mod tests;
