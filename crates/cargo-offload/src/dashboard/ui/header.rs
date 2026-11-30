//! The header bar: the title, the total upload and download speed with
//! their curves over the last 5 minutes (D-052), and the number of calls.

use offload_core::dashboard::Direction;
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Style},
    text::{Line, Span},
    widgets::Paragraph,
};

use super::{
    super::{app::App, theme},
    text,
};

const TITLE: &str = " cargo offload ";

/// Columns of a speed label: `↑ 1023.9 MiB/s` and a space, so the curve
/// after it does not move while the speed changes.
const LABEL_WIDTH: u16 = 15;

const WINDOW_LABEL: &str = " last 5 min";

/// A curve narrower than this shows too few samples to read a trend, so
/// the bar drops the curves first, and the window label before them. The
/// width follows from the content; it is no limit.
const CURVE_WIDTH_MIN: u16 = 8;

/// The bars of a curve cell, from empty to full, in eighths.
const BARS: [&str; 9] = [" ", "▁", "▂", "▃", "▄", "▅", "▆", "▇", "█"];

pub(super) fn render(frame: &mut Frame, area: Rect, app: &App) {
    let running = app
        .calls()
        .iter()
        .filter(|call| call.finished.is_none())
        .count();
    let done = app.calls().len() - running;
    let counts = Line::from(vec![
        Span::styled(format!("{running} running"), Style::new().fg(theme::TEXT)),
        Span::styled(format!(" · {done} done "), Style::new().fg(theme::MUTED)),
    ]);
    let counts_width = width_of(counts.width());
    let title_width = width_of(TITLE.chars().count());
    let window_width = width_of(WINDOW_LABEL.chars().count());
    // The parts besides the curves; the gaps are two columns each.
    let fixed = title_width + 2 * LABEL_WIDTH + 2 + 2 + counts_width;
    let free = area.width.saturating_sub(fixed);
    let (curve_width, window_width) = if free >= 2 * CURVE_WIDTH_MIN + window_width {
        ((free - window_width) / 2, window_width)
    } else if free >= 2 * CURVE_WIDTH_MIN {
        (free / 2, 0)
    } else {
        (0, 0)
    };
    let [
        title,
        up_label,
        up_curve,
        _,
        down_label,
        down_curve,
        window,
        _,
        counts_area,
    ] = Layout::horizontal([
        Constraint::Length(title_width),
        Constraint::Length(LABEL_WIDTH),
        Constraint::Length(curve_width),
        Constraint::Length(2),
        Constraint::Length(LABEL_WIDTH),
        Constraint::Length(curve_width),
        Constraint::Length(window_width),
        Constraint::Fill(1),
        Constraint::Length(counts_width),
    ])
    .areas(area);
    let bar = Style::new().fg(theme::TEXT).bg(theme::SURFACE);
    frame.render_widget(Paragraph::new("").style(bar), area);
    frame.render_widget(
        Paragraph::new(Span::styled(TITLE, Style::new().fg(theme::ACCENT).bold())),
        title,
    );
    for (direction, label, curve_area) in [
        (Direction::Up, up_label, up_curve),
        (Direction::Down, down_label, down_curve),
    ] {
        frame.render_widget(Paragraph::new(speed_label(app, direction)), label);
        let history = app.history();
        let values = history.columns(app.now(), usize::from(curve_area.width), direction);
        frame.render_widget(
            Paragraph::new(curve(
                &values,
                history.peak(direction),
                direction_color(direction),
            )),
            curve_area,
        );
    }
    frame.render_widget(
        Paragraph::new(Span::styled(WINDOW_LABEL, Style::new().fg(theme::MUTED))),
        window,
    );
    frame.render_widget(Paragraph::new(counts), counts_area);
}

fn width_of(columns: usize) -> u16 {
    u16::try_from(columns).unwrap_or(u16::MAX)
}

/// `↑ 5.3 MiB/s`: the total speed of the open transfers now.
fn speed_label(app: &App, direction: Direction) -> Line<'static> {
    let (up, down) = app.speeds();
    let (arrow, speed) = match direction {
        Direction::Up => ("↑", up),
        Direction::Down => ("↓", down),
    };
    Line::styled(
        format!("{arrow} {}", text::speed(speed)),
        Style::new().fg(direction_color(direction)).bold(),
    )
}

pub(super) fn direction_color(direction: Direction) -> Color {
    match direction {
        Direction::Up => theme::UP,
        Direction::Down => theme::DOWN,
    }
}

/// A curve of one row, scaled to `peak`. A column without a sample stays
/// empty; a sample of 0 shows as a dim base line, so the curve shows where
/// the dashboard started.
fn curve(values: &[Option<u64>], peak: u64, color: Color) -> Line<'static> {
    let spans: Vec<Span<'static>> = values
        .iter()
        .map(|value| match value {
            None => Span::raw(" "),
            Some(0) => Span::styled(BARS[1], Style::new().fg(theme::RULE)),
            Some(value) => {
                // `0 < value <= peak`, so the eighths lie in 1..=8.
                let eighths = (u128::from(*value) * 8)
                    .div_ceil(u128::from(peak.max(1)))
                    .clamp(1, 8);
                Span::styled(BARS[eighths as usize], Style::new().fg(color))
            }
        })
        .collect();
    Line::from(spans)
}

#[cfg(test)]
#[path = "header_tests.rs"]
mod tests;
