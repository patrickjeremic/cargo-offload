//! Drawing the dashboard in the style of the kvim editor (D-052): a header
//! bar, the calls, a thin rule with the title of the output, the output of
//! the selected call, and a status bar with the keys. No area has a frame;
//! thin straight lines and tinted bars separate them.

mod calls;
mod header;
mod text;

use offload_core::dashboard::CallState;
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::Style,
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph},
};

use self::calls::CallsLayout;
use super::{
    ansi::styled_line,
    app::{App, OutputView},
    theme,
};

/// Below this width a block cannot show its title, its compact stepper,
/// and its detail line next to each other's indent, so each call takes one
/// line. The width follows from the content; it is no limit.
const BLOCKS_WIDTH_MIN: u16 = 50;

/// The areas of the screen.
struct Areas {
    header: Rect,
    /// Everything between the header bar and the status bar.
    body: Rect,
    calls: Rect,
    layout: CallsLayout,
    /// The thin rule with the title of the output.
    rule: Rect,
    output: Rect,
    status: Rect,
}

impl Areas {
    fn of(area: Rect, app: &App) -> Self {
        let [header, _, body, status] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(0),
            Constraint::Length(1),
        ])
        .areas(area);
        // The calls take what they need, up to two thirds of the body, so
        // the output keeps at least a third. The share follows from the
        // screen; it is no limit.
        let budget = body.height.saturating_sub(1) * 2 / 3;
        let layout = if body.width >= BLOCKS_WIDTH_MIN && budget >= calls::BLOCK_HEIGHT {
            CallsLayout::Blocks
        } else {
            CallsLayout::Lines
        };
        let needed = calls::height(app.calls(), layout).min(budget);
        let [calls, rule, output] = Layout::vertical([
            Constraint::Length(needed),
            Constraint::Length(1),
            Constraint::Min(0),
        ])
        .areas(body);
        Self {
            header,
            body,
            calls,
            layout,
            rule,
            output,
            status,
        }
    }
}

pub(super) fn draw(frame: &mut Frame, app: &App) {
    frame.render_widget(
        Paragraph::new("").style(Style::new().fg(theme::TEXT).bg(theme::BASE)),
        frame.area(),
    );
    let areas = Areas::of(frame.area(), app);
    header::render(frame, areas.header, app);
    match app.selected_call() {
        None => waiting(frame, areas.body),
        Some(call) => {
            calls::render(frame, areas.calls, app, areas.layout);
            output(frame, &areas, call, app.view());
        }
    }
    status_bar(frame, areas.status, app);
}

/// The lines of output that one page shows, for the scroll keys.
pub(super) fn output_page(area: Rect, app: &App) -> usize {
    usize::from(Areas::of(area, app).output.height).max(1)
}

fn waiting(frame: &mut Frame, area: Rect) {
    let muted = Style::new().fg(theme::MUTED);
    frame.render_widget(
        Paragraph::new(vec![
            Line::styled(" Waiting for calls…", Style::new().fg(theme::TEXT).bold()),
            Line::default(),
            Line::styled(
                " Run `cargo offload <cargo command>` in another terminal.",
                muted,
            ),
            Line::styled(" The calls of this machine appear here.", muted),
        ]),
        area,
    );
}

/// The rule with the title and the position of the output, and the lines
/// of the view below it.
fn output(frame: &mut Frame, areas: &Areas, call: &CallState, view: OutputView) {
    let height = usize::from(areas.output.height);
    let total = call.output.len();
    let start = view.start(call, height);
    let end = (start + height).min(total);
    let rule = Style::new().fg(theme::RULE);
    let muted = Style::new().fg(theme::MUTED);
    let title = Line::from(vec![
        Span::styled("─ ", rule),
        Span::styled("output · ", muted),
        Span::styled(
            text::project_name(&call.project),
            Style::new().fg(theme::ACCENT).bold(),
        ),
        Span::styled(format!("  {} ", call.command.join(" ")), muted),
    ]);
    // Line numbers count from the start of the call, so they stay when
    // lines leave the tail.
    let position = if total == 0 {
        " no output ".to_owned()
    } else {
        let first = call.first_line;
        let number = |index: usize| first + index as u64;
        format!(
            " {}–{} of {} ",
            number(start + 1),
            number(end),
            number(total)
        )
    };
    let mut state = vec![Span::styled(position, muted)];
    if let OutputView::Paused { .. } = view {
        state.push(Span::styled(
            "paused · End to follow ",
            Style::new().fg(theme::WARNING).bold(),
        ));
    }
    state.push(Span::styled("─", rule));
    frame.render_widget(
        Block::new()
            .borders(Borders::TOP)
            .border_style(rule)
            .title(title)
            .title_top(Line::from(state).right_aligned()),
        areas.rule,
    );
    let lines: Vec<Line<'static>> = call.output[start..end]
        .iter()
        .map(|line| styled_line(line))
        .collect();
    frame.render_widget(Paragraph::new(lines), areas.output);
}

/// The status bar: the keys on the left, the selected call and whether the
/// selection follows the newest call (`auto`) or the user pinned it on
/// the right, as the mode line of kvim.
fn status_bar(frame: &mut Frame, area: Rect, app: &App) {
    let bar = Style::new().fg(theme::TEXT_DIM).bg(theme::SURFACE);
    frame.render_widget(Paragraph::new("").style(bar), area);
    let keys = [
        ("q", "quit"),
        ("↑↓", "select"),
        ("Home", "newest"),
        ("PgUp/PgDn", "scroll"),
        ("End", "follow"),
    ];
    let mut spans = vec![Span::raw(" ")];
    for (key, label) in keys {
        spans.push(Span::styled(key, Style::new().fg(theme::ACCENT).bold()));
        spans.push(Span::styled(
            format!(" {label}  "),
            Style::new().fg(theme::TEXT_DIM),
        ));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
    if let Some(index) = app.selected_index() {
        let mode = if app.is_pinned() { "pinned" } else { "auto" };
        frame.render_widget(
            Paragraph::new(Line::styled(
                format!("call {}/{} · {mode} ", index + 1, app.calls().len()),
                Style::new().fg(theme::MUTED),
            ))
            .right_aligned(),
            area,
        );
    }
}

#[cfg(test)]
#[path = "render_tests.rs"]
mod tests;
