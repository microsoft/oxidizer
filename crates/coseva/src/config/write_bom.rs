// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

/// Whether an emitter emits a UTF-8 byte-order mark.
///
/// For a worked example, see [`crate::config::FormatOptions`].
#[cfg_attr(any(test, feature = "serde"), derive(::serde::Serialize, ::serde::Deserialize))]
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum WriteBom {
    /// Do not emit a BOM.
    #[default]
    Omit,
    /// Emit one BOM before the first successfully encoded record.
    Emit,
}
