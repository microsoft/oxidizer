// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use super::*;
use crate::config::{Dialect, Limits, ParserSettings};
use crate::engine::{Advance, PHYSICAL_LINE_SCAN_BYTES};
use crate::format::Dynamic;

#[test]
fn split_crlf_exemption_requires_overflow_in_this_field_and_both_ending_bytes() {
    let input = b"prefix!ab\r\n";
    let engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::CSV, Limits::new(64, 2, 8)));
    assert!(engine.window_splits_crlf(input, 7, 10));
    assert!(!engine.window_splits_crlf(input, 8, 10));
    assert!(!engine.window_splits_crlf(input, 9, 10));
    assert!(!engine.window_splits_crlf(b"prefix!abc\n", 7, 10));
    assert!(!engine.window_splits_crlf(b"prefix!ab\rx", 7, 10));
    assert!(!engine.window_splits_crlf(b"prefix!ab\r", 7, 10));
}

#[test]
fn incomplete_comments_do_not_rescan_during_the_ignored_record_fixed_point() {
    let settings = ParserSettings::unheaded(
        Dialect {
            comment: Some(b'#'),
            ..Dialect::CSV
        },
        Limits::DEFAULT,
    );
    for completed_comments in 0..=2 {
        let mut engine = Engine::from_config_windowed(b"", settings.clone());
        let mut input = b"# complete\n".repeat(completed_comments);
        input.push(b'#');
        COMMENT_END_SEARCHES.with(|count| count.set(0));
        assert_eq!(engine.advance_window::<Dynamic>(&input, false).unwrap(), Advance::NeedMore);
        assert_eq!(COMMENT_END_SEARCHES.with(Cell::get), completed_comments + 1);

        input.extend_from_slice(b" comment\nvalue\n");
        COMMENT_END_SEARCHES.with(|count| count.set(0));
        assert_eq!(engine.advance_window::<Dynamic>(&input, false).unwrap(), Advance::Record);
        assert_eq!(COMMENT_END_SEARCHES.with(Cell::get), 1);
        assert_eq!(engine.location, input.len());
        let record = engine.record::<Dynamic>(&input).unwrap();
        assert_eq!(record.get(0), Some(b"value".as_slice()));
    }
}

#[test]
fn incomplete_quote_windows_defer_physical_line_scans_until_the_error_is_final() {
    let input = b"\"a\nb\nc";
    let mut engine = Engine::from_config_windowed(b"", ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
    PHYSICAL_LINE_SCAN_BYTES.with(|count| count.set(0));
    assert_eq!(engine.advance_window::<Dynamic>(input, false).unwrap(), Advance::NeedMore);
    assert_eq!(PHYSICAL_LINE_SCAN_BYTES.with(Cell::get), 0);

    let error = engine.advance_window_eagerly::<Dynamic>(input, true).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::UnterminatedQuotedField);
    assert_eq!(error.location().line, 3);
    assert!(PHYSICAL_LINE_SCAN_BYTES.with(Cell::get) > 0);
}
