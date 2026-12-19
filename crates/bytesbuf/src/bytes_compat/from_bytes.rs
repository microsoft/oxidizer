// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use bytes::Bytes;

use crate::BytesView;

impl From<Bytes> for BytesView {
    /// Converts a [`Bytes`] into a [`BytesView`] zero-copy.
    fn from(value: Bytes) -> Self {
        Self::from_owner(value)
    }
}
