// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

/// Automatic header emission for typed and Serde records.
#[cfg_attr(any(test, feature = "serde"), derive(::serde::Serialize, ::serde::Deserialize))]
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum WriteHeaders {
    /// Write the declared field names automatically.
    ///
    /// Whole-document helpers write [`crate::encoding::CsvEncode::field_names`]
    /// before the first row. On streaming writers, only the first successfully
    /// Serde-serialized value consumes automatic header generation, emitting a
    /// header only when that value is a named struct; ordinary non-Serde pushes
    /// do not consume it.
    #[default]
    Auto,
    /// Write data records only.
    None,
}
