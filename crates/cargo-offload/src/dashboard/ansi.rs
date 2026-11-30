//! The colors of Cargo output on the screen of the dashboard.
//!
//! With a terminal, the remote Cargo prints SGR escape sequences
//! (`ESC [ ... m`). They become styles. Every other escape sequence and
//! control character is dropped, so it cannot move the cursor of the
//! dashboard; a tab becomes a space.

use std::mem;

use ratatui::{
    style::{Color, Modifier, Style},
    text::{Line, Span},
};

const ESC: char = '\u{1b}';

/// One line of output as styled text.
pub(super) fn styled_line(text: &str) -> Line<'static> {
    let mut spans = Vec::new();
    let mut style = Style::new();
    let mut plain = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != ESC {
            match c {
                '\t' => plain.push(' '),
                c if c.is_control() => {}
                c => plain.push(c),
            }
            continue;
        }
        // A two-byte escape: drop its second character.
        if chars.next_if_eq(&'[').is_none() {
            chars.next();
            continue;
        }
        let Some(params) = sgr_params(&mut chars) else {
            continue;
        };
        if !plain.is_empty() {
            spans.push(Span::styled(mem::take(&mut plain), style));
        }
        style = apply_sgr(style, &params);
    }
    if !plain.is_empty() {
        spans.push(Span::styled(plain, style));
    }
    Line::from(spans)
}

/// Reads the rest of a control sequence after `ESC [`, up to its final
/// character. Returns the parameters of an SGR sequence, which ends with
/// `m`, and `None` for any other sequence.
fn sgr_params(chars: &mut impl Iterator<Item = char>) -> Option<String> {
    let mut params = String::new();
    for c in chars {
        if ('\u{40}'..='\u{7e}').contains(&c) {
            return (c == 'm').then_some(params);
        }
        params.push(c);
    }
    None
}

/// The style after the SGR parameters `params`, for example `1;32`.
fn apply_sgr(mut style: Style, params: &str) -> Style {
    let mut codes = params
        .split(';')
        .map(|code| code.parse::<u8>().unwrap_or(0));
    while let Some(code) = codes.next() {
        style = match code {
            0 => Style::new(),
            1 => style.add_modifier(Modifier::BOLD),
            2 => style.add_modifier(Modifier::DIM),
            3 => style.add_modifier(Modifier::ITALIC),
            4 => style.add_modifier(Modifier::UNDERLINED),
            22 => style.remove_modifier(Modifier::BOLD | Modifier::DIM),
            23 => style.remove_modifier(Modifier::ITALIC),
            24 => style.remove_modifier(Modifier::UNDERLINED),
            30..=37 => style.fg(basic(code - 30, false)),
            90..=97 => style.fg(basic(code - 90, true)),
            40..=47 => style.bg(basic(code - 40, false)),
            100..=107 => style.bg(basic(code - 100, true)),
            39 => style.fg(Color::Reset),
            49 => style.bg(Color::Reset),
            38 => extended_color(&mut codes).map_or(style, |color| style.fg(color)),
            48 => extended_color(&mut codes).map_or(style, |color| style.bg(color)),
            _ => style,
        };
    }
    style
}

/// The color after `38` or `48`: `5;<index>` or `2;<r>;<g>;<b>`.
fn extended_color(codes: &mut impl Iterator<Item = u8>) -> Option<Color> {
    match codes.next()? {
        5 => codes.next().map(Color::Indexed),
        2 => Some(Color::Rgb(codes.next()?, codes.next()?, codes.next()?)),
        _ => None,
    }
}

/// The color of SGR color number `index` (0 to 7).
fn basic(index: u8, bright: bool) -> Color {
    match (index, bright) {
        (0, false) => Color::Black,
        (1, false) => Color::Red,
        (2, false) => Color::Green,
        (3, false) => Color::Yellow,
        (4, false) => Color::Blue,
        (5, false) => Color::Magenta,
        (6, false) => Color::Cyan,
        (7, false) => Color::Gray,
        (0, true) => Color::DarkGray,
        (1, true) => Color::LightRed,
        (2, true) => Color::LightGreen,
        (3, true) => Color::LightYellow,
        (4, true) => Color::LightBlue,
        (5, true) => Color::LightMagenta,
        (6, true) => Color::LightCyan,
        _ => Color::White,
    }
}

#[cfg(test)]
#[path = "ansi_tests.rs"]
mod tests;
