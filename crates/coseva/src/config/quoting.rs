// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

/// When the emitter quotes a field.
///
/// For a worked example, see [`crate::config::FormatOptions`].
#[cfg_attr(any(test, feature = "serde"), derive(::serde::Serialize, ::serde::Deserialize))]
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum Quoting {
    /// Quote fields when needed to preserve their interpretation under the
    /// configured format.
    ///
    /// This covers structural bytes, edge whitespace that the format trims,
    /// ambiguous null markers, and cases such as quoting a single empty field
    /// as `""` so it does not read back as a zero-field record.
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
