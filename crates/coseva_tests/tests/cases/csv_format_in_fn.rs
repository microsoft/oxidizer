// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! `csv_format!` works inside a function body, and its expansion does not
//! pick up a `panic!` the caller has shadowed.

use coseva::config::{FormatOptions, Headers, ParseOptions};
use coseva::csv_format;
use coseva::stream::adapters::SliceReader;

#[test]
fn csv_format_in_fn() {
    #[expect(unused_macros, reason = "the format macro must not resolve this shadow")]
    macro_rules! panic {
        ($($tokens:tt)*) => {
            compile_error!("csv_format! must not use the caller's `panic!`")
        };
    }

    csv_format! {
        /// Declared where it is used.
        struct Local = FormatOptions::CSV.delimiter(b'|');
    }

    let mut parser = SliceReader::<Local>::new(b"left|right\n", ParseOptions::new().headers(Headers::None)).expect("parser");
    let mut line = parser.next_line().expect("read").expect("record");
    assert_eq!(line.record().expect("record").get(1), Some(&b"right"[..]));
}
