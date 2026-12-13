// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Invariant-owning storage for byte and UTF-8 records.

mod record_storage;
mod utf8_record_storage;

pub(crate) use record_storage::EndOffsets;
#[doc(inline)]
pub use record_storage::{
    FieldIter, FieldOffsetOverflow, MAX_FIELD_OFFSET, RecordFieldsRef, RecordStorage, TextValidity, encode_end_bounded, end_is_null,
    end_offset,
};
#[doc(inline)]
pub use utf8_record_storage::{CheckedRefill, Utf8FieldIter, Utf8FieldsRef, Utf8RecordError, Utf8RecordStorage};

#[cfg(test)]
mod tests;
