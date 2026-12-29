// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Public API contracts that do not need access to compressor internals.

#![allow(clippy::unwrap_used, reason = "test code")]

use std::num::{NonZeroU32, NonZeroU64};
use std::sync::LazyLock;

use bytesbuf::BytesBuf;
use compressors::format::Format;
use compressors::{DecompressorLimits, Level, Resources};

static RESOURCES: LazyLock<Resources> = LazyLock::new(Resources::new);

#[test]
fn compression_levels_accept_exactly_the_portable_range() {
    for level in 0..=Level::MAX.get() {
        assert_eq!(Level::new(level).map(Level::get), Some(level));
    }

    assert_eq!(Level::new(10), None);
    assert_eq!(Level::new(u8::MAX), None);
}

#[test]
fn compression_level_conversions_and_named_values_match() {
    assert_eq!(Level::MIN.get(), 0);
    assert_eq!(Level::FAST.get(), 1);
    assert_eq!(Level::DEFAULT.get(), 6);
    assert_eq!(Level::HIGH.get(), 9);
    assert_eq!(Level::MAX, Level::HIGH);
    assert_eq!(Level::default(), Level::DEFAULT);
    assert_eq!(Level::try_from(9).unwrap(), Level::HIGH);
    assert_eq!(u8::from(Level::HIGH), 9);

    let error = Level::try_from(10).unwrap_err();
    assert!(error.is_invalid_configuration(), "got {error}");
    assert!(error.to_string().contains("0..=9"), "the message must name the range: {error}");
}

#[test]
fn compression_levels_order_by_effort() {
    assert!(Level::MIN < Level::FAST);
    assert!(Level::FAST < Level::DEFAULT);
    assert!(Level::DEFAULT < Level::HIGH);
}

#[test]
fn decompressor_limit_fallbacks_fill_only_unset_bounds() {
    let fallbacks = DecompressorLimits::new()
        .max_ratio(NonZeroU32::new(100).unwrap())
        .max_output_len(NonZeroU64::new(4096).unwrap())
        .max_streams(NonZeroU64::new(8).unwrap());
    let limits = DecompressorLimits::new()
        .max_ratio(NonZeroU32::new(7).unwrap())
        .unbounded_output_len()
        .with_fallbacks(fallbacks);
    let expected = DecompressorLimits::new()
        .max_ratio(NonZeroU32::new(7).unwrap())
        .unbounded_output_len()
        .max_streams(NonZeroU64::new(8).unwrap());

    assert_eq!(limits, expected);
}

#[test]
fn decompressor_limit_fallbacks_fill_an_unset_output_bound() {
    let fallbacks = DecompressorLimits::new().max_output_len(NonZeroU64::new(4096).unwrap());
    let limits = DecompressorLimits::new()
        .max_ratio(NonZeroU32::new(7).unwrap())
        .with_fallbacks(fallbacks);
    let expected = DecompressorLimits::new()
        .max_ratio(NonZeroU32::new(7).unwrap())
        .max_output_len(NonZeroU64::new(4096).unwrap());

    assert_eq!(limits, expected);
}

#[test]
fn resources_expose_usable_allocator() {
    let resources = &RESOURCES;
    assert!(
        BytesBuf::with_capacity_in(16, resources.allocator().clone()).remaining_capacity() >= 16,
        "the allocator must be reachable"
    );
    assert!(format!("{resources:?}").contains("Resources"));
}

#[test]
fn resources_accept_custom_allocator() {
    let resources = Resources::new_in(std::alloc::Global);
    assert!(BytesBuf::with_capacity_in(16, resources.allocator().clone()).remaining_capacity() >= 16);
}

#[test]
fn every_enabled_runtime_format_round_trips() {
    let payload = b"runtime selected format ".repeat(200);

    for &format in Format::ALL {
        let compressed = compressors::format::compress(format, payload.as_slice(), &RESOURCES).unwrap();
        let plain = compressors::format::decompress(format, compressed, &RESOURCES).unwrap();

        assert_eq!(plain.to_vec(), payload, "{format:?} failed to round trip");
    }
}

#[test]
fn content_encoding_tokens_round_trip() {
    for &format in Format::ALL {
        let Some(token) = format.content_encoding() else {
            continue;
        };

        assert_eq!(
            Format::from_content_encoding(token),
            Some(format),
            "{format:?} did not survive its own token"
        );
    }
}

#[test]
fn unknown_content_encoding_tokens_are_rejected() {
    assert_eq!(Format::from_content_encoding("compress"), None);
    assert_eq!(Format::from_content_encoding("identity"), None);
}

#[test]
fn format_all_lists_exactly_the_enabled_formats() {
    let expected = usize::from(cfg!(feature = "deflate"))
        + usize::from(cfg!(feature = "zlib"))
        + usize::from(cfg!(feature = "gzip"))
        + usize::from(cfg!(feature = "brotli"))
        + usize::from(cfg!(feature = "zstd"));

    assert_eq!(Format::ALL.len(), expected);
}
