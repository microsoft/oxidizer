// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! An entry's `#[cfg]` gates every item `csv_format!` generates for it, not
//! only the struct, so an entry can be compiled out next to a live one. Its
//! other attributes stay on the struct.

use coseva::config::FormatOptions;
use coseva::csv_format;
use coseva::format::StaticFormat;

csv_format! {
    /// Never compiled.
    #[cfg(any())]
    pub struct Absent = FormatOptions::CSV.delimiter(b'|');
    /// Always compiled. Only `cfg` reaches the impls; `repr` there would be
    /// an error.
    #[cfg(all())]
    #[repr(C)]
    pub struct Present = FormatOptions::CSV.delimiter(b';');
    /// Compiled out by the second of two `cfg`s, in the form without `struct`.
    #[cfg(all())]
    #[cfg(any())]
    Gone = FormatOptions::CSV.delimiter(b'"');
}

#[test]
fn csv_format_cfg() {
    assert_eq!(Present::FORMAT, FormatOptions::CSV.delimiter(b';'));
}
