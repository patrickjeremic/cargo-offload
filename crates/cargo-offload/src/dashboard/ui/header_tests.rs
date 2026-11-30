use super::*;

#[test]
fn a_curve_scales_to_its_peak_and_keeps_empty_parts_empty() {
    let line = curve(
        &[None, Some(0), Some(1), Some(50), Some(100)],
        100,
        theme::UP,
    );
    let cells: Vec<(&str, Option<Color>)> = line
        .spans
        .iter()
        .map(|span| (span.content.as_ref(), span.style.fg))
        .collect();
    assert_eq!(
        cells,
        [
            (" ", None),
            ("▁", Some(theme::RULE)),
            ("▁", Some(theme::UP)),
            ("▄", Some(theme::UP)),
            ("█", Some(theme::UP)),
        ]
    );
}
