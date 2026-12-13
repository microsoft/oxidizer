// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use super::*;
use crate::config::{Dialect, Limits, ParserSettings};

#[test]
fn skipped_prefix_bounds_include_equal_byte_limits_but_not_equal_delimiter_counts() {
    for limits in [Limits::new(4, 8, 3), Limits::new(8, 4, 3)] {
        let engine = Engine::from_config(b"", ParserSettings::unheaded(Dialect::PIPE, limits));
        for (prefix, fits) in [
            (&b""[..], true),
            (&b"ab"[..], true),
            (&b"abcd"[..], true),
            (&b"abcde"[..], false),
            (&b"||"[..], true),
            (&b"|||"[..], false),
            (&b"|x||"[..], false),
            (&b",,,"[..], true),
        ] {
            assert_eq!(engine.skipped_prefix_fits_limits(prefix), fits, "{limits:?}: {prefix:?}");
        }
    }
}
