// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Runtime support referenced by generated resolvers.

mod scan;
mod scanned_path;

pub use alloc::borrow::Cow;

pub use scan::{scan_segments, seg_bytes, split_verb, substr};
pub use scanned_path::{INLINE_SEGMENTS, InvalidPath, ScannedPath, scan_path, with_scanned_path};

pub use crate::route_match::RouteMatch;
pub use crate::route_table::{RouteHit, RouteTemplate, route_hit};
