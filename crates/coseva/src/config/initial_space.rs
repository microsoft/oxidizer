// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

/// Treatment of spaces immediately after a field separator.
#[cfg_attr(any(test, feature = "serde"), derive(::serde::Serialize, ::serde::Deserialize))]
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum InitialSpace {
    /// Preserve spaces as field data.
    #[default]
    Preserve,
    /// Skip spaces before the field begins.
    Skip,
}
