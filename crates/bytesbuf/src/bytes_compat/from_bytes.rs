// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use bytes::Bytes;

use crate::BytesView;

impl From<Bytes> for BytesView {
    /// Converts a [`Bytes`] instance into a [`BytesView`] without copying payload bytes.
    fn from(value: Bytes) -> Self {
        Self::from_owner(value)
    }
}
