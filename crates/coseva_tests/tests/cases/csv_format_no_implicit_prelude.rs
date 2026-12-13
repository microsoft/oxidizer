// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! `csv_format!` expands inside a `#![no_implicit_prelude]` module, so it
//! names nothing through the prelude.

mod formats {
    #![no_implicit_prelude]

    ::coseva::csv_format! {
        /// Declared without the standard prelude in scope.
        pub struct Pipes = ::coseva::config::FormatOptions::CSV.delimiter(b'|');
    }
}

use coseva::config::FormatOptions;
use coseva::format::StaticFormat;

#[test]
#[expect(
    clippy::default_constructed_unit_structs,
    reason = "exercise the Default implementation generated without the prelude"
)]
fn csv_format_no_implicit_prelude() {
    assert_eq!(formats::Pipes::FORMAT, FormatOptions::CSV.delimiter(b'|'));
    assert_eq!(formats::Pipes, formats::Pipes::default());
}
