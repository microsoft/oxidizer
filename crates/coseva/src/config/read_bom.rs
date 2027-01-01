// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

/// How leading UTF-8 byte-order marks are handled.
///
/// For a worked example, see [`crate::config::FormatOptions`].
#[cfg_attr(any(test, feature = "serde"), derive(::serde::Serialize, ::serde::Deserialize))]
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum ReadBom {
    /// Strip one leading UTF-8 BOM.
    #[default]
    Detect,
    /// Preserve a leading BOM as field data.
    Preserve,
    /// Reject an input beginning with a UTF-8 BOM.
    Reject,
}
