//! The calls: a block of plain lines for each running call (its title, its
//! phase stepper, and its progress or its current line), one line for
//! each finished call, and one line for each call on a narrow screen.

use std::{cmp::Ordering, mem, time::Duration};

use offload_core::dashboard::{CallState, Finished, Phase, Transfer};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::Style,
    text::{Line, Span},
    widgets::Paragraph,
};

use super::{
    super::{app::App, theme},
    header::direction_color,
    text::{self, fitting},
};

/// How the calls show.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CallsLayout {
    /// A running call is a block of three lines and a blank line; a
    /// finished call is one line.
    Blocks,
    /// Each call is one line.
    Lines,
}

/// Rows of the block of a running call: the title, the stepper, the
/// detail line, and the blank line that separates it from the next call.
pub(super) const BLOCK_HEIGHT: u16 = 4;

/// Columns before the stepper and the detail line of a block, so they
/// stand under the project name of the title.
const INDENT: u16 = 3;

/// The phases that a call goes through, in their order, for the stepper.
const STEPS: [Phase; 5] = [
    Phase::Snapshot,
    Phase::DevShell,
    Phase::Upload(Transfer::new(None)),
    Phase::Build,
    Phase::TargetSync(Transfer::new(None)),
];

/// The place of a phase in the stepper, relative to the current phase.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Done,
    Current,
    Later,
}

impl Step {
    fn of(index: usize, current: usize) -> Self {
        match index.cmp(&current) {
            Ordering::Less => Self::Done,
            Ordering::Equal => Self::Current,
            Ordering::Greater => Self::Later,
        }
    }

    fn symbol(self) -> &'static str {
        match self {
            Self::Done => "●",
            Self::Current => "◉",
            Self::Later => "○",
        }
    }

    fn style(self) -> Style {
        match self {
            Self::Done => Style::new().fg(theme::OK),
            Self::Current => Style::new().fg(theme::ACCENT).bold(),
            Self::Later => Style::new().fg(theme::MUTED),
        }
    }
}

/// The rows that the calls take in `layout`.
pub(super) fn height(calls: &[CallState], layout: CallsLayout) -> u16 {
    calls
        .iter()
        .map(|call| item_height(call, layout))
        .fold(0, u16::saturating_add)
}

fn item_height(call: &CallState, layout: CallsLayout) -> u16 {
    match (layout, call.finished) {
        (CallsLayout::Blocks, None) => BLOCK_HEIGHT,
        (CallsLayout::Blocks, Some(_)) | (CallsLayout::Lines, _) => 1,
    }
}

pub(super) fn render(frame: &mut Frame, area: Rect, app: &App, layout: CallsLayout) {
    let calls = app.calls();
    let Some(selected) = app.selected_index() else {
        return;
    };
    // The first shown call: the earliest one that keeps the selected call
    // on the screen.
    let mut first = selected;
    let mut used = item_height(&calls[selected], layout);
    while first > 0 {
        let above = item_height(&calls[first - 1], layout);
        if used + above > area.height {
            break;
        }
        first -= 1;
        used += above;
    }
    let name_width = calls
        .iter()
        .map(|call| text::project_name(&call.project).chars().count())
        .max()
        .unwrap_or(0);
    let mut y = area.y;
    for (index, call) in calls.iter().enumerate().skip(first) {
        let height = item_height(call, layout);
        if y + height > area.bottom() {
            break;
        }
        let row = Rect::new(area.x, y, area.width, height);
        let is_selected = index == selected;
        match (layout, call.finished) {
            (CallsLayout::Blocks, None) => block(frame, row, call, app, is_selected),
            (CallsLayout::Blocks | CallsLayout::Lines, Some(finished)) => {
                let width = usize::from(row.width);
                let line = finished_line(call, finished, app, name_width, width);
                line_row(frame, row, line, is_selected);
            }
            (CallsLayout::Lines, None) => {
                let line = running_line(call, app, name_width, usize::from(row.width));
                line_row(frame, row, line, is_selected);
            }
        }
        y += height;
    }
}

/// One line on the whole width of `row`.
fn line_row(frame: &mut Frame, row: Rect, line: Line<'static>, is_selected: bool) {
    band(frame, row, is_selected);
    frame.render_widget(Paragraph::new(line), row);
}

/// The band of the selection behind the row of the selected call, as the
/// file tree of kvim marks its selected file.
fn band(frame: &mut Frame, row: Rect, is_selected: bool) {
    if is_selected {
        frame.render_widget(
            Paragraph::new("").style(Style::new().bg(theme::SELECTION)),
            row,
        );
    }
}

/// The block of a running call: the title, the stepper, and the progress
/// of its transfer or its current line.
fn block(frame: &mut Frame, area: Rect, call: &CallState, app: &App, is_selected: bool) {
    let [title, steps, detail] = Layout::vertical([Constraint::Length(1); 3]).areas(area);
    let elapsed = Line::styled(
        format!(" {} ", text::elapsed(call, app.now())),
        Style::new().fg(theme::MUTED),
    );
    let [left, right] = Layout::horizontal([
        Constraint::Fill(1),
        Constraint::Length(u16::try_from(elapsed.width()).unwrap_or(0)),
    ])
    .areas(title);
    let project = Span::styled(
        format!(" {}", text::project_name(&call.project)),
        Style::new().fg(theme::TEXT).bold(),
    );
    let command = Span::styled(
        format!("  {}", call.command.join(" ")),
        Style::new().fg(theme::MUTED),
    );
    let host = Span::styled(format!(" · {}", call.host), Style::new().fg(theme::MUTED));
    let line = fitting(
        usize::from(left.width),
        vec![
            Line::from(vec![project.clone(), command.clone(), host]),
            Line::from(vec![project, command]),
        ],
    );
    band(frame, title, is_selected);
    frame.render_widget(Paragraph::new(line), left);
    frame.render_widget(Paragraph::new(elapsed), right);

    let [_, steps] =
        Layout::horizontal([Constraint::Length(INDENT), Constraint::Fill(1)]).areas(steps);
    frame.render_widget(
        Paragraph::new(stepper(&call.phase, usize::from(steps.width))),
        steps,
    );
    let [_, detail] =
        Layout::horizontal([Constraint::Length(INDENT), Constraint::Fill(1)]).areas(detail);
    match call.phase.transfer() {
        Some(transfer) => frame.render_widget(
            Paragraph::new(progress(call, transfer, usize::from(detail.width))),
            detail,
        ),
        None => activity(frame, detail, call),
    }
}

/// The phases of a call: the done ones marked, the current one
/// highlighted, the later ones dim. The installations of plain mode
/// (rustup, toolchain) happen only on the first use of a host or a
/// toolchain, so they show only while they run, between the upload and
/// the build; the local copy from sibling worktrees shows only while it
/// runs, before the target sync. A phase that this version does not know
/// shows alone, by its name.
fn stepper(phase: &Phase, width: usize) -> Line<'static> {
    let mut steps: Vec<&Phase> = STEPS.iter().collect();
    let position = |found: fn(&Phase) -> bool| {
        STEPS
            .iter()
            .position(found)
            .expect("STEPS holds the upload and the target sync")
    };
    match phase {
        Phase::Rustup | Phase::Toolchain => {
            steps.insert(position(|step| matches!(step, Phase::Upload(_))) + 1, phase);
        }
        Phase::LocalCopy(_) => {
            steps.insert(position(|step| matches!(step, Phase::TargetSync(_))), phase);
        }
        Phase::Snapshot
        | Phase::DevShell
        | Phase::Upload(_)
        | Phase::Build
        | Phase::TargetSync(_)
        | Phase::Other { .. } => {}
    }
    let Some(current) = steps
        .iter()
        .position(|step| mem::discriminant(*step) == mem::discriminant(phase))
    else {
        return Line::styled(format!("◉ {}", phase.name()), Step::Current.style());
    };
    let rule = Style::new().fg(theme::RULE);
    let mut full = Vec::new();
    let mut compact = Vec::new();
    for (index, step_phase) in steps.iter().enumerate() {
        let step = Step::of(index, current);
        if index > 0 {
            full.push(Span::styled(" ── ", rule));
            compact.push(Span::styled("─", rule));
        }
        let named = format!("{} {}", step.symbol(), step_phase.name());
        full.push(Span::styled(named.clone(), step.style()));
        compact.push(Span::styled(
            if step == Step::Current {
                named
            } else {
                step.symbol().to_owned()
            },
            step.style(),
        ));
    }
    fitting(width, vec![Line::from(full), Line::from(compact)])
}

/// `upload ━━━━━━━━━━──── 24%  9.1 MiB / 38.2 MiB · 5.3 MiB/s · ~6s left`;
/// without a known total, the bytes and the speed alone. Narrow screens
/// drop the bytes first, then the speed, then the bar.
fn progress(call: &CallState, transfer: &Transfer, width: usize) -> Line<'static> {
    let color = call
        .phase
        .direction()
        .map_or(theme::ACCENT, direction_color);
    let label = Span::styled(call.phase.name().to_owned(), Style::new().fg(color).bold());
    let mut bytes = match transfer.total {
        Some(total) => format!("{} / {}", text::size(transfer.done), text::size(total)),
        None => text::size(transfer.done),
    };
    if matches!(call.phase, Phase::TargetSync(_)) && call.from_siblings > 0 {
        bytes.push_str(&format!(
            " + {} from worktrees",
            text::size(call.from_siblings)
        ));
    }
    let speed = text::speed(transfer.speed);
    let left = time_left(transfer);
    let line = |bar_width: usize, details: &[&str]| {
        let mut spans = vec![label.clone()];
        if let Some(ratio) = transfer.ratio().filter(|_| bar_width > 0) {
            // The ratio lies in 0..=1, so the products fit.
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let (filled, percent) = (
                (ratio * bar_width as f64).round() as usize,
                (ratio * 100.0).round() as u8,
            );
            spans.push(Span::raw(" "));
            spans.push(Span::styled("━".repeat(filled), Style::new().fg(color)));
            spans.push(Span::styled(
                "━".repeat(bar_width - filled),
                Style::new().fg(theme::RULE),
            ));
            spans.push(Span::styled(
                format!(" {percent:>3}%"),
                Style::new().fg(theme::TEXT),
            ));
        }
        if !details.is_empty() {
            spans.push(Span::styled(
                format!("  {}", details.join(" · ")),
                Style::new().fg(theme::MUTED),
            ));
        }
        Line::from(spans)
    };
    let all: Vec<&str> = [Some(bytes.as_str()), Some(speed.as_str()), left.as_deref()]
        .into_iter()
        .flatten()
        .collect();
    let without_bytes = &all[1..];
    let without_speed = &all[2..];
    fitting(
        width,
        vec![
            line(24, &all),
            line(12, &all),
            line(12, without_bytes),
            line(12, without_speed),
            line(0, without_speed),
            line(0, &[]),
        ],
    )
}

/// The time until the transfer reaches its total at its mean speed, when
/// the total is known and bytes flow.
fn time_left(transfer: &Transfer) -> Option<String> {
    let rest = transfer
        .total?
        .checked_sub(transfer.done)
        .filter(|rest| *rest > 0)?;
    if transfer.speed == 0 {
        return None;
    }
    let seconds = rest.div_ceil(transfer.speed);
    Some(format!(
        "~{} left",
        text::duration(Duration::from_secs(seconds))
    ))
}

/// The current line of a call on the left and its crate counts on the
/// right. The counts take at most a third of the width: first their long
/// form, then their short forms, then nothing.
fn activity(frame: &mut Frame, area: Rect, call: &CallState) {
    let count = crate_counts(call)
        .into_iter()
        .find(|label| label.chars().count() <= usize::from(area.width) / 3)
        .map(|label| Line::styled(label, Style::new().fg(theme::MUTED)));
    let count_width = count.as_ref().map_or(0, |count| count.width() + 2);
    let [current, count_area] = Layout::horizontal([
        Constraint::Fill(1),
        Constraint::Length(u16::try_from(count_width).unwrap_or(0)),
    ])
    .areas(area);
    let line = text::current_line(&call.output)
        .unwrap_or_else(|| Line::styled("no output yet", Style::new().fg(theme::MUTED).italic()));
    frame.render_widget(Paragraph::new(line), current);
    if let Some(count) = count {
        frame.render_widget(Paragraph::new(count).right_aligned(), count_area);
    }
}

/// The crate counts of a call, from the long form to the shortest: the
/// `n/total` of Cargo's latest progress line when one came, else each kind
/// with a line: `Compiling` lines as compiled, `Checking` lines as
/// checked. Empty while Cargo reported no crate.
fn crate_counts(call: &CallState) -> Vec<String> {
    if let Some(progress) = call.progress {
        return vec![format!("{}/{}", progress.done, progress.total)];
    }
    match (call.compiled, call.checked) {
        (0, 0) => Vec::new(),
        (count, 0) => vec![
            format!("{count} crates compiled"),
            format!("{count} crates"),
        ],
        (0, count) => vec![format!("{count} crates checked"), format!("{count} crates")],
        (compiled, checked) => vec![
            format!("{compiled} crates compiled · {checked} checked"),
            format!("{compiled} compiled · {checked} checked"),
            format!("{} crates", compiled.saturating_add(checked)),
        ],
    }
}

/// ` ✓ app-a   build · 12m55s · exit 0`.
fn finished_line(
    call: &CallState,
    finished: Finished,
    app: &App,
    name_width: usize,
    width: usize,
) -> Line<'static> {
    let (mark, color) = if finished.exit_code == 0 {
        ("✓", theme::OK)
    } else {
        ("✗", theme::FAIL)
    };
    let mark = Span::styled(format!(" {mark} "), Style::new().fg(color).bold());
    let project = Span::styled(
        format!("{:<name_width$}", text::project_name(&call.project)),
        Style::new().fg(theme::TEXT),
    );
    let muted = Style::new().fg(theme::MUTED);
    let elapsed = text::elapsed(call, app.now());
    let exit = format!("exit {}", finished.exit_code);
    fitting(
        width,
        vec![
            Line::from(vec![
                mark.clone(),
                project.clone(),
                Span::styled(
                    format!("  {} · {elapsed} · {exit}", call.command.join(" ")),
                    muted,
                ),
            ]),
            Line::from(vec![
                mark.clone(),
                project.clone(),
                Span::styled(format!("  {elapsed} · {exit}"), muted),
            ]),
            Line::from(vec![
                mark,
                project,
                Span::styled(format!("  {exit}"), muted),
            ]),
        ],
    )
}

/// ` ◉ app  upload 24% · 1m12s`: a running call on a narrow screen.
fn running_line(call: &CallState, app: &App, name_width: usize, width: usize) -> Line<'static> {
    let color = call
        .phase
        .direction()
        .map_or(theme::ACCENT, direction_color);
    let mark = Span::styled(" ◉ ", Step::Current.style());
    let project = Span::styled(
        format!("{:<name_width$}  ", text::project_name(&call.project)),
        Style::new().fg(theme::TEXT),
    );
    let phase = Span::styled(call.phase.name().to_owned(), Style::new().fg(color));
    let detail = match call.phase.transfer().and_then(Transfer::ratio) {
        Some(ratio) => Some(format!("{:.0}%", ratio * 100.0)),
        None => crate_counts(call).pop(),
    };
    let muted = Style::new().fg(theme::MUTED);
    let elapsed = text::elapsed(call, app.now());
    let mut candidates = Vec::new();
    if let Some(detail) = detail {
        candidates.push(Line::from(vec![
            mark.clone(),
            project.clone(),
            phase.clone(),
            Span::styled(format!(" {detail} · {elapsed}"), muted),
        ]));
    }
    candidates.push(Line::from(vec![
        mark.clone(),
        project.clone(),
        phase.clone(),
        Span::styled(format!(" · {elapsed}"), muted),
    ]));
    candidates.push(Line::from(vec![mark, project, phase]));
    fitting(width, candidates)
}

#[cfg(test)]
#[path = "calls_tests.rs"]
mod tests;
