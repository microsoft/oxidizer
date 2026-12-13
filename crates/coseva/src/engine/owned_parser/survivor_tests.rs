// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use super::*;
use crate::config::{Dialect, ParserSettings};

#[test]
fn quoted_scan_reports_the_first_record_limit_byte_before_or_inside_the_content() {
    for (input, quote_start, record_limit, error_byte, preceding) in [
        (&b"skip\n\"abcdef\""[..], 5, 4, 10, None),
        (&b"skip\na,\"value\""[..], 7, 2, 8, Some(&b"a"[..])),
    ] {
        let mut engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::CSV, Limits::new(record_limit, 64, 8)));
        engine.location = quote_start;
        let mut output = RecordStorage::new();
        if let Some(field) = preceding {
            output.append_field(field);
        }
        let error = engine
            .parse_owned_quoted_field(input, &mut output, 5)
            .expect_err("the quote must not extend the record scan window");
        assert_eq!(error.kind(), ErrorKind::RecordTooLarge { limit: record_limit });
        assert_eq!(error.location().byte, error_byte);
        assert_eq!(error.location().field, usize::from(preceding.is_some()));
        assert_eq!(output.iter().collect::<Vec<_>>(), preceding.into_iter().collect::<Vec<_>>());
    }
}

#[test]
fn delimiter_after_a_quoted_field_counts_against_the_original_record_boundary() {
    let input = b"skip\na,b,\"c\",tail";
    for limit in [7, 8] {
        let mut engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::CSV, Limits::new(limit, 64, 8)));
        engine.location = 9;
        let result = engine.finish_owned_quoted_field(input, 3, 5, 12);
        if limit == 7 {
            let error = result.expect_err("the delimiter is the eighth byte of this record");
            assert_eq!(error.kind(), ErrorKind::RecordTooLarge { limit: 7 });
            assert_eq!(error.location().byte, 13);
            assert_eq!(error.location().field, 3);
        } else {
            assert_eq!(
                result.expect("a delimiter exactly at the record limit starts the next field"),
                ControlFlow::Continue(())
            );
        }
        assert_eq!(engine.location, 13);
    }
}
