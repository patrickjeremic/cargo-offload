//! Drawing the dashboard, in the layout and the colors of `mbx tui`: a
//! header with the totals, the table of calls, the output of the selected
//! call, and a footer with the keys.

use std::{path::Path, rc::Rc};

use offload_core::dashboard::{CallState, Transfer};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::Style,
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Cell, Paragraph, Row, Table, TableState, Wrap},
};

use super::{ansi::styled_line, app::App, theme};

/// Characters of the progress bar in the table.
const BAR_WIDTH: usize = 10;

pub(super) fn draw(frame: &mut Frame, app: &App) {
    frame.render_widget(
        Block::default().style(Style::new().fg(theme::TEXT).bg(theme::BACKGROUND)),
        frame.area(),
    );
    let areas = main_areas(frame.area());
    header(frame, areas[0], app);
    if app.calls().is_empty() {
        frame.render_widget(
            Paragraph::new(
                "Waiting for calls…\n\nRun `cargo offload <cargo command>` in another \
                 terminal.\nThe calls of this machine appear here.",
            )
            .wrap(Wrap { trim: false })
            .block(panel(" Calls ")),
            areas[1],
        );
    } else {
        let body = body_areas(areas[1], app);
        call_table(frame, body[0], app);
        output(frame, body[1], app);
    }
    footer(frame, areas[2]);
}

/// The lines of output that one page shows, for the scroll keys.
pub(super) fn output_page(area: Rect, app: &App) -> usize {
    let body = body_areas(main_areas(area)[1], app);
    usize::from(body[1].height.saturating_sub(2)).max(1)
}

fn main_areas(area: Rect) -> Rc<[Rect]> {
    Layout::vertical([
        Constraint::Length(3),
        Constraint::Min(0),
        Constraint::Length(1),
    ])
    .split(area)
}

/// The table gets a row for each call, up to half of the body; the output
/// gets the rest.
fn body_areas(area: Rect, app: &App) -> Rc<[Rect]> {
    let rows = u16::try_from(app.calls().len()).unwrap_or(u16::MAX);
    let table = rows
        .saturating_add(3)
        .min(area.height / 2)
        .max(4.min(area.height));
    Layout::vertical([Constraint::Length(table), Constraint::Min(0)]).split(area)
}

fn panel(title: impl Into<Line<'static>>) -> Block<'static> {
    Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(theme::BORDER))
        .style(Style::new().fg(theme::TEXT).bg(theme::PANEL))
        .title_style(Style::new().fg(theme::ACCENT).bold())
        .title(title)
}

fn header(frame: &mut Frame, area: Rect, app: &App) {
    let running = app
        .calls()
        .iter()
        .filter(|call| call.finished.is_none())
        .count();
    let finished = app.calls().len() - running;
    let block = panel(" cargo offload ").title_top(
        Line::styled(
            format!(" {running} running "),
            Style::new().fg(theme::HIT).bold(),
        )
        .right_aligned(),
    );
    let (up, down) = app.speeds();
    let summary = Line::from(vec![
        Span::styled(
            format!("↑ {}/s", size(up)),
            Style::new().fg(theme::ACCENT).bold(),
        ),
        Span::raw("  "),
        Span::styled(
            format!("↓ {}/s", size(down)),
            Style::new().fg(theme::ACCENT).bold(),
        ),
        Span::styled(
            format!("  · {running} running · {finished} finished"),
            Style::new().fg(theme::MUTED),
        ),
    ]);
    frame.render_widget(Paragraph::new(summary).block(block), area);
}

fn call_table(frame: &mut Frame, area: Rect, app: &App) {
    let wide = area.width >= 110;
    let mut labels = vec!["project"];
    let mut widths = vec![Constraint::Min(12)];
    if wide {
        labels.push("host");
        widths.push(Constraint::Length(12));
    }
    labels.extend(["command", "phase", "progress"]);
    widths.extend([
        Constraint::Min(12),
        Constraint::Length(11),
        Constraint::Length(u16::try_from(BAR_WIDTH).unwrap_or(10) + 5),
    ]);
    let numeric_from = labels.len();
    if wide {
        labels.push("bytes");
        widths.push(Constraint::Length(21));
    }
    labels.extend(["speed", "time", "exit"]);
    widths.extend([
        Constraint::Length(12),
        Constraint::Length(7),
        Constraint::Length(4),
    ]);

    let rows = app.calls().iter().map(|call| {
        let mut cells = vec![Cell::from(project_name(&call.project))];
        if wide {
            cells.push(Cell::from(call.host.clone()));
        }
        cells.push(Cell::from(call.command.join(" ")));
        cells.push(Cell::from(phase_label(call)));
        let transfer = call.phase.transfer().filter(|_| call.finished.is_none());
        cells.push(Cell::from(Span::styled(
            transfer.map(bar).unwrap_or_default(),
            Style::new().fg(theme::ACCENT),
        )));
        if wide {
            cells.push(right(transfer.map(bytes).unwrap_or_default(), Style::new()));
        }
        cells.push(right(
            transfer
                .map(|transfer| format!("{}/s", size(transfer.speed)))
                .unwrap_or_default(),
            Style::new(),
        ));
        cells.push(right(elapsed(call, app), Style::new().fg(theme::MUTED)));
        cells.push(match call.finished {
            None => Cell::from(""),
            Some(finished) => right(
                finished.exit_code.to_string(),
                Style::new().fg(if finished.exit_code == 0 {
                    theme::HIT
                } else {
                    theme::MISS
                }),
            ),
        });
        Row::new(cells)
    });
    let header = Row::new(labels.iter().enumerate().map(|(index, label)| {
        let line = Line::from(*label);
        Cell::from(if index >= numeric_from {
            line.right_aligned()
        } else {
            line
        })
    }))
    .style(Style::new().fg(theme::MUTED).bold());
    let selected = app.selected_index().unwrap_or(0);
    let table = Table::new(rows, widths)
        .header(header)
        .highlight_symbol("▸ ")
        .row_highlight_style(Style::new().bg(theme::SELECTION).bold())
        .block(panel(format!(
            " Calls · {}/{} ",
            selected + 1,
            app.calls().len()
        )));
    // As `mbx tui`: the selected row stays visible, also after a resize.
    let offset = (selected + 1).saturating_sub(usize::from(area.height.saturating_sub(3)));
    let mut state = TableState::default()
        .with_selected(app.selected_index())
        .with_offset(offset);
    frame.render_stateful_widget(table, area, &mut state);
}

fn output(frame: &mut Frame, area: Rect, app: &App) {
    let Some(call) = app.selected_call() else {
        return;
    };
    let height = usize::from(area.height.saturating_sub(2));
    let total = call.output.len();
    let scroll = app.scroll().min(total.saturating_sub(height.max(1)));
    let end = total - scroll;
    let start = end.saturating_sub(height);
    let mode = if scroll == 0 { "latest" } else { "history" };
    let position = if total == 0 {
        "no output".to_owned()
    } else {
        format!("{}–{end} of {total}", start + 1)
    };
    let block = panel(format!(
        " Output · {} · cargo {} · {mode} ",
        project_name(&call.project),
        call.command.join(" ")
    ))
    .title_bottom(Line::from(format!(" {position} ")).right_aligned());
    let lines: Vec<Line<'static>> = call.output[start..end]
        .iter()
        .map(|line| styled_line(line))
        .collect();
    frame.render_widget(Paragraph::new(lines).block(block), area);
}

fn footer(frame: &mut Frame, area: Rect) {
    let keys = [
        ("q", "quit"),
        ("↑↓", "call"),
        ("PgUp/Dn", "scroll"),
        ("End", "latest"),
    ];
    let spans: Vec<Span<'static>> = keys
        .into_iter()
        .flat_map(|(key, label)| {
            [
                Span::styled(key, Style::new().fg(theme::ACCENT).bold()),
                Span::styled(format!(" {label}  "), Style::new().fg(theme::MUTED)),
            ]
        })
        .collect();
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn right(value: String, style: Style) -> Cell<'static> {
    Cell::from(Line::styled(value, style).right_aligned())
}

/// The last folder name of the worktree path.
fn project_name(project: &str) -> String {
    Path::new(project).file_name().map_or_else(
        || project.to_owned(),
        |name| name.to_string_lossy().into_owned(),
    )
}

fn phase_label(call: &CallState) -> Span<'static> {
    match call.finished {
        None => Span::styled(
            call.phase.name().to_owned(),
            Style::new().fg(theme::HIT).bold(),
        ),
        Some(finished) if finished.exit_code == 0 => {
            Span::styled("finished", Style::new().fg(theme::MUTED))
        }
        Some(_) => Span::styled("failed", Style::new().fg(theme::MISS).bold()),
    }
}

/// A bar of [`BAR_WIDTH`] characters and the percentage, or the bytes
/// alone while the total is unknown.
fn bar(transfer: &Transfer) -> String {
    let Some(ratio) = transfer.ratio() else {
        return "·".repeat(BAR_WIDTH);
    };
    // The ratio lies in 0..=1, so the products fit.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let (filled, percent) = (
        (ratio * BAR_WIDTH as f64).round() as usize,
        (ratio * 100.0).round() as u8,
    );
    format!(
        "{}{} {percent:>3}%",
        "█".repeat(filled),
        "░".repeat(BAR_WIDTH - filled)
    )
}

fn bytes(transfer: &Transfer) -> String {
    match transfer.total {
        Some(total) => format!("{} / {}", size(transfer.done), size(total)),
        None => size(transfer.done),
    }
}

/// Bytes with binary units and one decimal.
fn size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["KiB", "MiB", "GiB", "TiB", "PiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    // Display only: the precision loss above 2^53 bytes does not show.
    #[allow(clippy::cast_precision_loss)]
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

/// The time since the start, or from the start to the end.
fn elapsed(call: &CallState, app: &App) -> String {
    let end = call.finished.map_or(app.now(), |finished| finished.ended);
    let total = end.since(call.started).as_secs();
    let (hours, minutes, seconds) = (total / 3600, total / 60 % 60, total % 60);
    match (hours, minutes) {
        (0, 0) => format!("{seconds}s"),
        (0, _) => format!("{minutes}m{seconds:02}s"),
        _ => format!("{hours}h{minutes:02}m"),
    }
}

#[cfg(test)]
#[path = "ui_tests.rs"]
mod tests;
