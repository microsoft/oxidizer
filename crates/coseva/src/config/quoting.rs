// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

/// When the emitter quotes a field.
///
/// For a worked example, see [`crate::config::FormatOptions`].
#[cfg_attr(any(test, feature = "serde"), derive(::serde::Serialize, ::serde::Deserialize))]
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum Quoting {
    /// Quote only fields containing structural bytes.
    #[default]
    Necessary,
    /// Quote every field.
    Always,
    /// Never quote fields. Structurally ambiguous fields are rejected.
    Never,
    /// Quote fields that are not valid Rust floating-point spellings.
    NonNumeric,
    /// Write fields verbatim even when the result is structurally ambiguous.
    Raw,
}
