// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

/// Automatic header emission for typed and Serde records.
#[cfg_attr(any(test, feature = "serde"), derive(::serde::Serialize, ::serde::Deserialize))]
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum WriteHeaders {
    /// Write the declared field names of the first record.
    #[default]
    Auto,
    /// Write data records only.
    None,
}
