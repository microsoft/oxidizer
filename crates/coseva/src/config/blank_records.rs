// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

/// How physical blank lines are handled.
///
/// For a worked example, see [`crate::config::FormatOptions`].
#[cfg_attr(any(test, feature = "serde"), derive(::serde::Serialize, ::serde::Deserialize))]
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum BlankRecords {
    /// Return a blank line as a record containing one empty field.
    #[default]
    Preserve,
    /// Ignore physical blank lines.
    Skip,
}
