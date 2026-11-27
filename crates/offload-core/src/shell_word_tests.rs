use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

use super::*;

#[test]
fn quotes_plain_text_in_single_quotes() {
    assert_eq!(ShellWord::quote("build").unwrap().as_str(), "'build'");
}

#[test]
fn quotes_empty_string_as_empty_word() {
    assert_eq!(ShellWord::quote("").unwrap().as_str(), "''");
}

#[test]
fn replaces_each_single_quote() {
    assert_eq!(ShellWord::quote("'").unwrap().as_str(), r"''\'''");
    assert_eq!(ShellWord::quote("a''b").unwrap().as_str(), r"'a'\'''\''b'");
}

#[test]
fn keeps_other_bytes_literal() {
    let value = "$x `y` \\ \"z\"\n\tü";
    assert_eq!(
        ShellWord::quote(value).unwrap().as_str(),
        format!("'{value}'")
    );
}

#[test]
fn rejects_nul_byte() {
    assert_eq!(ShellWord::quote("a\0b"), Err(QuoteError::Nul));
}

#[test]
fn rejects_os_string_that_is_not_utf8() {
    let value = OsStr::from_bytes(b"a\xffb");
    assert_eq!(ShellWord::quote_os(value), Err(QuoteError::NotUtf8));
}

#[test]
fn quotes_utf8_os_string() {
    let word = ShellWord::quote_os(OsStr::new("--release")).unwrap();
    assert_eq!(word.as_str(), "'--release'");
}

#[test]
fn home_path_anchors_the_quoted_path_at_home() {
    let word = ShellWord::home_path(".cache/it's").unwrap();
    assert_eq!(word.as_str(), r#""$HOME"/'.cache/it'\''s'"#);
}

#[test]
fn home_path_rejects_an_empty_absolute_or_nul_path() {
    assert_eq!(ShellWord::home_path(""), Err(QuoteError::EmptyHomePath));
    assert_eq!(
        ShellWord::home_path("/home/me/.cache"),
        Err(QuoteError::AbsoluteHomePath)
    );
    assert_eq!(ShellWord::home_path("a\0b"), Err(QuoteError::Nul));
}
