//! The colors of the dashboard: the palette of the kvim editor
//! (`crates/kvim-tui/src/theme.rs` in github.com/ko1N/kvim, tokyonight
//! night with a darkened base), so both tools look like one family. The
//! dashboard paints its own background, so it looks the same on dark and
//! light terminals.

use ratatui::style::Color;

/// The background of the screen (kvim `BASE`).
pub(super) const BASE: Color = Color::Rgb(0x11, 0x13, 0x17);
/// The band of the header bar and of the status bar (kvim `SURFACE`).
pub(super) const SURFACE: Color = Color::Rgb(0x16, 0x1a, 0x20);
/// Normal text (kvim `TEXT`).
pub(super) const TEXT: Color = Color::Rgb(0xc0, 0xca, 0xf5);
/// The text of the status bar (kvim `TEXT_DIM`).
pub(super) const TEXT_DIM: Color = Color::Rgb(0xa9, 0xb1, 0xd6);
/// Secondary text and later phases (kvim `NON_TEXT`).
pub(super) const MUTED: Color = Color::Rgb(0x54, 0x5c, 0x7e);
/// The thin rules between the areas and the base line of a curve (kvim
/// `TEXT_MUTED`).
pub(super) const RULE: Color = Color::Rgb(0x3b, 0x42, 0x61);
/// Titles and the current phase (kvim `TITLE`).
pub(super) const ACCENT: Color = Color::Rgb(0x7a, 0xa2, 0xf7);
/// The band of the selected call (kvim `POPUP_SELECTION_BACKGROUND`, the
/// selected row of its file tree).
pub(super) const SELECTION: Color = Color::Rgb(0x34, 0x3a, 0x55);
/// Done phases and calls that succeeded (kvim `HINT`).
pub(super) const OK: Color = Color::Rgb(0x1a, 0xbc, 0x9c);
/// Calls that failed (kvim `ERROR`).
pub(super) const FAIL: Color = Color::Rgb(0xdb, 0x4b, 0x4b);
/// The mark of an output view that does not follow (kvim `WARNING`).
pub(super) const WARNING: Color = Color::Rgb(0xe0, 0xaf, 0x68);
/// The upload (kvim `INFO`).
pub(super) const UP: Color = Color::Rgb(0x0d, 0xb9, 0xd7);
/// The download of the target sync (kvim `SYNTAX_CONSTRUCTOR`).
pub(super) const DOWN: Color = Color::Rgb(0xbb, 0x9a, 0xf7);
