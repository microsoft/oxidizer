// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Serialization codecs for converting typed values to/from bytes via serde.
//!
//! These codecs serialize values into [`BytesView`] using a caller-supplied memory provider,
//! avoiding heap allocations. The serialized bytes can then flow through
//! compression, encryption, and network I/O without additional copies.

use std::borrow::Cow;

use bytesbuf::alloc::BufferAllocator;
use bytesbuf::{BytesBuf, BytesView};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::transform::DecodeOutcome;
use crate::{Codec, Encoder, Error};

const FORMAT_VERSION: u8 = 1;

/// An encoder that serializes values to [`BytesView`] using postcard (one-directional).
#[derive(Debug, Clone)]
pub(crate) struct PostcardEncoder {
    allocator: BufferAllocator,
}

impl PostcardEncoder {
    #[must_use]
    pub(crate) fn new(allocator: BufferAllocator) -> Self {
        Self { allocator }
    }
}

impl<T: Serialize + Send + Sync> Encoder<T, BytesView> for PostcardEncoder {
    fn encode(&self, value: &T) -> Result<BytesView, Error> {
        encode(value, &self.allocator)
    }
}

/// A bidirectional codec that serializes and deserializes values using postcard.
#[derive(Debug, Clone)]
pub(crate) struct PostcardCodec {
    allocator: BufferAllocator,
}

impl PostcardCodec {
    #[must_use]
    pub(crate) fn new(allocator: BufferAllocator) -> Self {
        Self { allocator }
    }
}

impl<T: Serialize + Send + Sync> Encoder<T, BytesView> for PostcardCodec {
    fn encode(&self, value: &T) -> Result<BytesView, Error> {
        encode(value, &self.allocator)
    }
}

impl<T: Serialize + DeserializeOwned + Send + Sync> Codec<T, BytesView> for PostcardCodec {
    fn decode(&self, value: BytesView) -> Result<DecodeOutcome<T>, Error> {
        let bytes = to_contiguous(&value);
        let Some((version, payload)) = bytes.split_first() else {
            return Ok(DecodeOutcome::SoftFailure("empty payload"));
        };

        if *version != FORMAT_VERSION {
            return Ok(DecodeOutcome::SoftFailure("format version mismatch"));
        }

        match postcard::from_bytes(payload) {
            Ok(value) => Ok(DecodeOutcome::Value(value)),
            Err(_) => Ok(DecodeOutcome::SoftFailure("deserialization failed")),
        }
    }
}

fn encode<T: Serialize + Send + Sync>(value: &T, allocator: &BufferAllocator) -> Result<BytesView, Error> {
    let mut buf = BytesBuf::new_in(allocator.clone());
    buf.put_byte(FORMAT_VERSION);
    postcard::to_io(value, &mut buf).map_err(Error::from_source)?;
    Ok(buf.into_view())
}

fn to_contiguous(view: &BytesView) -> Cow<'_, [u8]> {
    let first = view.first_slice();
    if first.len() == view.len() {
        Cow::Borrowed(first)
    } else {
        let mut buf = Vec::with_capacity(view.len());
        for slice in view.slices() {
            buf.extend_from_slice(slice);
        }
        Cow::Owned(buf)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contiguous_decode_input_borrows_original_backing() {
        let view = BytesView::from(vec![1, 13, 17]);
        let contiguous = to_contiguous(&view);
        assert!(matches!(contiguous, Cow::Borrowed(_)));
        assert_eq!(contiguous.as_ref(), [1, 13, 17]);
        assert_eq!(contiguous.as_ptr(), view.first_slice().as_ptr());
    }

    #[test]
    fn multi_span_decode_input_flattens_into_owned() {
        let view = BytesView::from_views([BytesView::from_static(b"ab"), BytesView::from_static(b"cd")]);
        let contiguous = to_contiguous(&view);
        assert!(matches!(contiguous, Cow::Owned(_)));
        assert_eq!(contiguous.as_ref(), b"abcd");
    }

    #[test]
    fn decode_empty_payload_returns_soft_failure() {
        let codec = PostcardCodec::new(BufferAllocator::global());
        let empty = BytesView::from(Vec::<u8>::new());
        let result: Result<DecodeOutcome<String>, Error> = codec.decode(empty);
        assert!(matches!(result.unwrap(), DecodeOutcome::SoftFailure("empty payload")));
    }

    #[test]
    fn decode_wrong_format_version_returns_soft_failure() {
        let codec = PostcardCodec::new(BufferAllocator::global());
        let mut data = vec![0xFF];
        data.extend_from_slice(&postcard::to_allocvec(&"hello".to_string()).unwrap());
        let view = BytesView::from(data);
        let result: Result<DecodeOutcome<String>, Error> = codec.decode(view);
        assert!(matches!(result.unwrap(), DecodeOutcome::SoftFailure("format version mismatch")));
    }

    #[test]
    fn decode_corrupt_payload_returns_soft_failure() {
        let codec = PostcardCodec::new(BufferAllocator::global());
        let data = vec![FORMAT_VERSION, 0xFF, 0xFE, 0xFD];
        let view = BytesView::from(data);
        let result: Result<DecodeOutcome<String>, Error> = codec.decode(view);
        assert!(matches!(result.unwrap(), DecodeOutcome::SoftFailure("deserialization failed")));
    }
}
