// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Demonstrates how to manually extract the "how many slices in a `BytesView`" metric from an app.
//!
//! This is for internal use only, to help fine-tune the internal memory layout of `BytesView`.
//!
//! Reporting via metrics pipeline (e.g. OpenTelemetry) is also possible but out of scope here.

use bytesbuf::{BytesBuf, BytesView};
use nm::Report;

fn main() {
    let sample1 = BytesBuf::from_slice(b"Hello, world!").into_view();
    let sample4 = BytesView::from_views([sample1.clone(), sample1.clone(), sample1.clone(), sample1]);
    let _sample16 = BytesView::from_views([sample4.clone(), sample4.clone(), sample4.clone(), sample4]);

    println!("{}", Report::collect());
}
