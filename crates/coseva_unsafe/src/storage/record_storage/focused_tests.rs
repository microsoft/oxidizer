// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use alloc::vec;
use alloc::vec::Vec;
use core::alloc::Layout;
use core::hash::{Hash, Hasher};
use core::ptr::NonNull;
use core::slice;
use std::collections::hash_map::DefaultHasher;
use std::panic::{self, AssertUnwindSafe};

use super::allocation_test_support::{expect_allocation_failure, expect_reallocation, live_allocations};
use super::{EXCESS_FACTOR, EndOffsets, FLOOR, MAX_FIELD_OFFSET, NullBits, RecordStorage};

#[derive(Default)]
struct RecordingHasher {
    bytes: Vec<u8>,
}

impl Hasher for RecordingHasher {
    fn finish(&self) -> u64 {
        0
    }

    fn write(&mut self, bytes: &[u8]) {
        self.bytes.extend_from_slice(&bytes.len().to_le_bytes());
        self.bytes.extend_from_slice(bytes);
    }
}

fn recorded_hash_inputs(record: &RecordStorage) -> Vec<u8> {
    let mut hasher = RecordingHasher::default();
    record.hash(&mut hasher);
    hasher.bytes
}

#[test]
fn owner_lifecycles_never_treat_empty_or_inline_storage_as_heap_allocations() {
    let before = live_allocations();
    drop(EndOffsets::default());
    drop(NullBits::new());
    let inline = NullBits::default();
    drop(inline.clone());
    drop(inline);
    let mut ends = EndOffsets::with_capacity(1);
    ends.push(7);
    ends.truncate(2);
    assert_eq!(ends.as_slice(), [7]);
    drop(ends);
    let mut bits = NullBits::new();
    bits.set(64, true);
    drop(bits);
    assert_eq!(live_allocations(), before);
}

#[test]
fn trimming_independently_handles_the_first_leading_or_trailing_space() {
    for prefix in [0, 1, 64] {
        for (field, expected) in [
            (b" left".as_slice(), b"left".as_slice()),
            (b"right\t".as_slice(), b"right".as_slice()),
            (b"\r both \n".as_slice(), b"both".as_slice()),
            (b"unchanged".as_slice(), b"unchanged".as_slice()),
        ] {
            let mut storage = RecordStorage::new();
            for _ in 0..prefix {
                storage.append_field(b"prefix");
            }
            storage.append_field(field);
            storage.append_null_field();
            storage.append_field(b"tail");
            let capacities = (storage.field_capacity(), storage.byte_capacity());
            for _ in 0..2 {
                storage.trim_fields_ascii();
                for index in 0..prefix {
                    assert_eq!(storage.get(index), Some(b"prefix".as_slice()));
                }
                assert_eq!(storage.get(prefix), Some(expected));
                assert_eq!(storage.get(prefix + 1), Some(b"".as_slice()));
                assert_eq!(storage.is_null(prefix + 1), Some(true));
                assert_eq!(storage.get(prefix + 2), Some(b"tail".as_slice()));
                assert_eq!(storage.len(), prefix + 3);
                assert_eq!((storage.field_capacity(), storage.byte_capacity()), capacities);
            }
        }
    }
}

#[test]
fn shrinking_empty_storage_releases_field_owners_and_preserves_empty_operations() {
    let baseline = live_allocations();
    for fields in [0, 8] {
        for bytes in [0, 16] {
            let mut storage = RecordStorage::with_capacity(fields, bytes);
            assert_eq!(storage.ends.as_slice(), []);
            assert_eq!(storage.ends.as_mut_slice(), []);
            assert!(storage.clone().is_empty());
            storage.clone_from(&RecordStorage::new());
            assert!(storage.is_empty());
            storage.shrink_to_fit();
            assert_eq!(storage.field_capacity(), 0);
            assert_eq!(storage.byte_capacity(), 0);
            assert_eq!(storage.ends.raw_ptr(), NonNull::<usize>::dangling().as_ptr());
            assert_eq!(storage.ends.len(), 0);
            assert_eq!(live_allocations(), baseline);
        }
    }
}

#[test]
fn full_offset_owners_reuse_exact_fits_and_only_double_when_a_new_field_is_appended() {
    for fields in [1, 8] {
        let mut storage = RecordStorage::with_capacity(fields, 0);
        storage.append_empty_fields(fields);
        let pointer = storage.ends.raw_ptr();
        storage.set_null_aware(true);
        storage.set_null_aware(false);
        assert!(!storage.null_aware());
        assert!(storage.is_ascii_certified());
        assert_eq!(storage.field_capacity(), fields);
        storage.shrink_to_fit();
        assert_eq!(storage.ends.raw_ptr(), pointer);
        let source = storage.clone();
        storage.clone_from(&source);
        assert_eq!(storage.ends.raw_ptr(), pointer);
        assert_eq!(storage.field_capacity(), fields);
        storage.append_empty_fields(0);
        assert_eq!(storage.len(), fields);
        storage.append_field(b"");
        assert_eq!(storage.len(), fields + 1);
        assert_eq!(storage.field_capacity(), fields * 2);
        assert!(storage.iter().all(<[u8]>::is_empty));
    }
    let mut source = RecordStorage::with_capacity(17, 0);
    source.append_empty_fields(17);
    let mut destination = RecordStorage::with_capacity(8, 0);
    destination.append_empty_fields(8);
    destination.clone_from(&source);
    assert_eq!(destination, source);
    assert_eq!(destination.field_capacity(), source.len());
}

#[test]
fn empty_byte_appends_do_not_allocate_and_later_growth_does_not_repeat_the_initial_reservation() {
    for operation in 0..3 {
        let mut storage = RecordStorage::new();
        match operation {
            0 => storage.extend_bytes(b""),
            1 => storage.append_field(b""),
            _ => storage.push_field(b"", MAX_FIELD_OFFSET),
        }
        assert_eq!(storage.byte_capacity(), 0);
        assert_eq!(storage.bytes(), []);
        let mut storage = RecordStorage::with_capacity(2, 1);
        storage.append_field(b"x");
        match operation {
            0 => {
                storage.extend_bytes(b"y");
                storage.finish_field();
            }
            1 => storage.append_field(b"y"),
            _ => storage.push_field(b"y", MAX_FIELD_OFFSET),
        }
        assert_eq!(storage.len(), 2);
        assert_eq!(storage.byte_capacity(), 8);
        assert_eq!(storage.iter().collect::<Vec<_>>(), [b"x", b"y"]);
    }
}

#[test]
fn field_replacement_only_shifts_following_offsets_when_the_length_changes() {
    for replacement in [b"ONE".as_slice(), b"", b"longer"] {
        let mut storage = RecordStorage::new();
        for field in [b"one".as_slice(), b"two", b"three"] {
            storage.append_field(field);
        }
        super::SHIFTED_END_UPDATES.set(0);
        assert!(storage.set_field(0, replacement, MAX_FIELD_OFFSET));
        assert_eq!(storage.iter().collect::<Vec<_>>(), [replacement, b"two", b"three"]);
        assert_eq!(super::SHIFTED_END_UPDATES.get(), if replacement.len() == 3 { 0 } else { 2 });
    }
    let mut storage = RecordStorage::new();
    storage.append_empty_fields(1);
    assert!(storage.is_ascii_certified());
    assert!(storage.set_field(0, b"", MAX_FIELD_OFFSET));
    assert!(storage.is_ascii_certified());
}

#[test]
fn truncation_clears_discarded_nulls_before_new_fields_reuse_their_indices() {
    for fields in [0, 1, 62, 63, 64, 65] {
        let mut storage = RecordStorage::new();
        if fields != 0 {
            storage.append_empty_fields(fields);
        }
        storage.append_null_field();
        storage.truncate_storage(fields, 0);
        assert_eq!(storage.len(), fields);
        storage.append_field(b"new");
        assert_eq!(storage.get(fields), Some(b"new".as_slice()));
        assert_eq!(storage.is_null(fields), Some(false));
    }
}

#[test]
fn no_op_truncation_and_null_marking_preserve_uncommitted_bytes() {
    for fields in [0, 1] {
        let mut storage = RecordStorage::new();
        if fields != 0 {
            storage.append_field(b"kept");
        }
        storage.extend_bytes(b"pending");
        let original = storage.clone();
        storage.truncate(fields);
        assert_eq!(storage, original);
        if fields == 0 {
            storage.mark_null_fields(|_| panic!("there are no committed fields to classify"));
            assert_eq!(storage, original);
        }
    }
    let mut storage = RecordStorage::new();
    storage.append_field(b"NULL");
    let mut calls = Vec::new();
    storage.mark_null_fields(|field| {
        calls.push(field.to_vec());
        field == b"NULL"
    });
    assert_eq!(calls, [b"NULL"]);
    assert_eq!(storage.bytes(), []);
    assert_eq!(storage.is_null(0), Some(true));
    assert!(storage.null_aware());
}

#[test]
fn equality_and_hashing_skip_absent_nulls_and_never_probe_beyond_the_committed_fields() {
    for fields in [1, 63, 64, 65] {
        for has_null in [false, true] {
            let mut storage = RecordStorage::new();
            storage.append_empty_fields(fields);
            if has_null {
                storage.set_null(fields - 1, MAX_FIELD_OFFSET);
            }
            let clone = storage.clone();
            super::NULL_PROBES.set(0);
            assert_eq!(storage, clone);
            assert_eq!(super::NULL_PROBES.get(), if has_null { fields * 2 } else { 0 });
            super::NULL_PROBES.set(0);
            let mut hasher = DefaultHasher::new();
            Hash::hash(&storage, &mut hasher);
            assert_eq!(super::NULL_PROBES.get(), if has_null { fields } else { 0 });
        }
    }
}

#[test]
fn null_truncation_keeps_only_existing_bits_without_extending_initialized_heap_words() {
    for inline in [false, true] {
        let indices = if inline { [0, NullBits::INLINE_BITS - 1] } else { [0, 64] };
        for limit in [
            0,
            1,
            NullBits::INLINE_BITS - 1,
            NullBits::INLINE_BITS,
            NullBits::INLINE_BITS + 1,
            65,
            128,
            129,
            192,
            256,
            usize::MAX,
        ] {
            let mut bits = NullBits::new();
            for index in indices {
                bits.set(index, true);
            }
            let before = live_allocations();
            bits.truncate(limit);
            assert_eq!(live_allocations(), before);
            for index in 0..=300 {
                assert_eq!(
                    bits.is_null(index),
                    indices.contains(&index) && index < limit,
                    "inline={inline}, limit={limit}, index={index}"
                );
            }
        }
    }
}

#[test]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
fn clearing_nulls_beyond_initialized_words_does_not_touch_reserved_storage() {
    let mut bits = NullBits::new();
    bits.set(64, true);
    let pointer = bits.heap_ptr();
    // SAFETY: the test allocator initializes the entire requested allocation,
    // including reserved words that production code must not read or modify.
    let reserved = unsafe { slice::from_raw_parts(pointer.add(4), 2) }.to_vec();
    for index in [128, 129, 192, 193, 255] {
        bits.set(index, false);
        // SAFETY: these are the same two initialized-by-the-observer reserved words.
        let after = unsafe { slice::from_raw_parts(pointer.add(4), 2) };
        assert_eq!(after, reserved);
        assert!(!bits.is_null(index));
        assert!(bits.is_null(64));
    }
}

#[test]
fn cloning_inline_nulls_into_heap_storage_reuses_and_eventually_releases_the_owner() {
    for nonempty in [false, true] {
        let baseline = live_allocations();
        {
            let mut source = NullBits::new();
            if nonempty {
                source.set(1, true);
            }
            let mut destination = NullBits::new();
            destination.set(255, true);
            let pointer = destination.heap_ptr();
            let allocated = live_allocations();
            destination.clone_from_bits(&source);
            assert!(destination.is_heap());
            assert_eq!(destination.heap_ptr(), pointer);
            assert_eq!(live_allocations(), allocated);
            for index in 0..=300 {
                assert_eq!(destination.is_null(index), nonempty && index == 1);
            }
        }
        assert_eq!(live_allocations(), baseline);
    }
}

#[test]
fn field_boundaries_reject_the_first_missing_index_without_mutating_the_record() {
    for fields in [0, 1, 7, 8, 9, 64, 65] {
        let mut record = RecordStorage::new();
        for _ in 0..fields {
            record.append_field(b"x");
        }
        let original = record.clone();
        for index in [fields, fields + 1, usize::MAX] {
            assert_eq!(record.get(index), None);
            assert_eq!(record.range(index), None);
            assert_eq!(record.is_null(index), None);
            assert_eq!(record.try_set_field_equal(index, b""), None);
            assert!(!record.set_field(index, b"", MAX_FIELD_OFFSET));
            assert!(!record.set_null(index, MAX_FIELD_OFFSET));
            assert_eq!(record, original);
        }
    }
}

#[test]
fn reclaiming_typed_buffers_uses_their_real_element_layout_and_target_capacity() {
    fn check<T: Clone + Default>() {
        for len in [0, 1, FLOOR, FLOOR + 1] {
            let capacity = (FLOOR + 1) * EXCESS_FACTOR + 1;
            let mut buffer = vec![T::default(); len];
            buffer.reserve_exact(capacity - len);
            let old = Layout::array::<T>(buffer.capacity()).unwrap();
            let keep = len.max(FLOOR);
            expect_reallocation(old, keep * size_of::<T>(), || {
                RecordStorage::reclaim_buffer(&mut buffer);
            });
            assert_eq!(buffer.len(), len);
            assert_eq!(buffer.capacity(), keep);
        }
    }
    check::<u8>();
    check::<u32>();
    check::<[u64; 2]>();

    let mut zst = vec![(); FLOOR * EXCESS_FACTOR + 1];
    zst.truncate(1);
    RecordStorage::reclaim_buffer(&mut zst);
    assert_eq!(zst.len(), 1);
}

#[test]
fn raw_allocation_failure_reports_the_requested_layout() {
    let before = live_allocations();
    {
        let mut bits = NullBits::new();
        expect_allocation_failure(Layout::array::<u64>(6).unwrap(), || bits.set(64, true));
        assert!(!bits.is_null(64));
    }
    {
        let mut bits = NullBits::new();
        bits.set(64, true);
        expect_allocation_failure(Layout::array::<u64>(11).unwrap(), || bits.set(512, true));
        assert!(bits.is_null(64));
        assert!(!bits.is_null(512));
        expect_allocation_failure(Layout::array::<u64>(4).unwrap(), || bits.clone());
    }
    {
        let mut ends = EndOffsets::new();
        expect_allocation_failure(Layout::array::<usize>(9).unwrap(), || ends.push(1));
        assert_eq!(ends.as_slice(), []);
    }
    {
        let mut ends = EndOffsets::with_capacity(2);
        ends.push(3);
        ends.push(7);
        let pointer = ends.raw_ptr();
        expect_allocation_failure(Layout::array::<usize>(5).unwrap(), || ends.push(11));
        assert_eq!(ends.as_slice(), [3, 7]);
        assert_eq!(ends.raw_ptr(), pointer);
        assert_eq!(ends.capacity(), 2);
    }
    {
        let mut ends = EndOffsets::with_capacity(8);
        for end in 1..=3 {
            ends.push(end);
        }
        expect_allocation_failure(Layout::array::<usize>(4).unwrap(), || ends.shrink_to_fit());
        assert_eq!(ends.as_slice(), [1, 2, 3]);
        assert_eq!(ends.capacity(), 8);
    }
    {
        let mut ends = EndOffsets::with_capacity(FLOOR * EXCESS_FACTOR + 1);
        ends.push(1);
        expect_allocation_failure(Layout::array::<usize>(FLOOR + 1).unwrap(), || {
            ends.reclaim();
        });
        assert_eq!(ends.as_slice(), [1]);
    }
    {
        let mut buffer = Vec::<u8>::with_capacity(FLOOR * EXCESS_FACTOR + 1);
        buffer.push(1);
        expect_allocation_failure(Layout::array::<u8>(FLOOR).unwrap(), || {
            RecordStorage::reclaim_buffer(&mut buffer);
        });
        assert_eq!(buffer, [1]);
        assert_eq!(buffer.capacity(), FLOOR * EXCESS_FACTOR + 1);
    }
    assert_eq!(live_allocations(), before);
}

#[test]
fn cloning_null_words_reuses_sufficient_capacity_including_an_exact_fit() {
    for (source_index, destination_index) in [(64, 255), (255, 64), (256, 511)] {
        let mut source = NullBits::new();
        source.set(source_index, true);
        let mut destination = NullBits::new();
        destination.set(destination_index, true);
        let pointer = destination.heap_ptr();
        let before = live_allocations();
        destination.clone_from_bits(&source);
        assert_eq!(destination.heap_ptr(), pointer);
        assert_eq!(live_allocations(), before);
        for index in 0..=source_index.max(destination_index) {
            assert_eq!(destination.is_null(index), index == source_index);
        }
        destination.clone_from_bits(&NullBits::new());
        let empty_copy = destination.clone();
        assert!(empty_copy.is_empty_fast());
        assert!(!empty_copy.is_heap());
        assert_eq!(live_allocations(), before);
    }
}

#[test]
fn raw_byte_mutations_invalidate_ascii_certification_and_empty_appends_preserve_it() {
    for operation in 0..4 {
        for bytes in [b"".as_slice(), b"\xff"] {
            let mut storage = RecordStorage::new();
            storage.append_field(b"ascii");
            // SAFETY: the only stored bytes are the ASCII literal above.
            unsafe { storage.certify_ascii() };
            match operation {
                0 => storage.append_bytes(bytes),
                1 => storage.extend_bytes(bytes),
                2 => storage.append_field(bytes),
                _ => storage.push_field(bytes, MAX_FIELD_OFFSET),
            }
            assert_eq!(storage.is_ascii_certified(), bytes.is_empty());
            assert_eq!(
                storage.text_validity(),
                if bytes.is_empty() {
                    super::TextValidity::Ascii
                } else {
                    super::TextValidity::Unknown
                },
            );
        }
    }
    let mut storage = RecordStorage::new();
    let (bytes, ends) = storage.parts_mut();
    assert_eq!(bytes.as_slice(), []);
    assert_eq!(ends.capacity(), 8);
    assert!(!storage.is_ascii_certified());
}

#[test]
fn truncation_only_certifies_ascii_when_no_committed_or_uncommitted_bytes_remain() {
    for first in [b"".as_slice(), b"\xff"] {
        let mut storage = RecordStorage::new();
        storage.append_field(first);
        storage.append_field(b"\xff");
        storage.truncate(1);
        assert_eq!(storage.get(0), Some(first));
        assert_eq!(storage.is_ascii_certified(), first.is_empty());
    }
    let mut storage = RecordStorage::new();
    storage.append_empty_fields(1);
    storage.extend_bytes(b"\xff");
    storage.truncate_storage(1, 1);
    assert_eq!(storage.bytes(), b"\xff");
    assert!(!storage.is_ascii_certified());
    storage.truncate_storage(1, 0);
    assert!(storage.is_ascii_certified());
}

#[test]
fn equality_is_symmetric_and_equal_records_hash_identically_after_heap_nulls_are_cleared() {
    fn hash(record: &RecordStorage) -> u64 {
        let mut hasher = DefaultHasher::new();
        record.hash(&mut hasher);
        hasher.finish()
    }
    let mut ordinary = RecordStorage::new();
    ordinary.append_empty_fields(140);
    let mut previously_null = ordinary.clone();
    previously_null.set_null(100, MAX_FIELD_OFFSET);
    assert_ne!(ordinary, previously_null);
    assert_ne!(previously_null, ordinary);
    assert!(previously_null.set_field(100, b"", MAX_FIELD_OFFSET));
    assert_eq!(ordinary, previously_null);
    assert_eq!(previously_null, ordinary);
    assert_eq!(hash(&ordinary), hash(&previously_null));
}

#[test]
fn bounded_end_encoding_rejects_the_first_invalid_offset_for_both_null_states() {
    for max_offset in [0, 1, 7, MAX_FIELD_OFFSET - 1, MAX_FIELD_OFFSET, usize::MAX] {
        let effective = max_offset.min(MAX_FIELD_OFFSET);
        for offset in [0, effective, effective + 1] {
            for is_null in [false, true] {
                let result = super::encode_end_bounded(offset, is_null, max_offset);
                if offset <= effective {
                    let encoded = result.expect("an in-range offset is representable");
                    assert_eq!(super::end_offset(encoded), offset);
                    assert_eq!(super::end_is_null(encoded), is_null);
                } else {
                    let err = result.expect_err("out-of-range offset must fail");
                    assert_eq!(err.offset(), offset);
                    assert_eq!(err.max_offset(), effective);
                }
            }
        }
    }
}

#[test]
fn sparse_null_growth_is_amortized_and_accounts_for_every_allocated_word() {
    let before = live_allocations();
    let mut bits = NullBits::new();
    let mut written = Vec::new();
    for (index, capacity) in [(64, 4), (255, 4), (256, 8), (511, 8), (512, 16), (1023, 16), (1024, 32), (4096, 65)] {
        bits.set(index, true);
        written.push(index);
        assert_eq!(
            live_allocations(),
            (before.0 + 1, before.1 + (capacity + 2) * size_of::<u64>()),
            "index={index}",
        );
        for &earlier in &written {
            assert!(bits.is_null(earlier), "lost index={earlier} after index={index}");
        }
    }
    drop(bits);
    assert_eq!(live_allocations(), before);
    let mut sparse = NullBits::new();
    sparse.set(256, true);
    assert_eq!(live_allocations(), (before.0 + 1, before.1 + 7 * size_of::<u64>()),);
}

#[test]
fn initial_storage_reservations_and_growth_preserve_the_small_allocation_budget() {
    for fields in [0, 1, 7, 8, 9] {
        let mut storage = RecordStorage::new();
        storage.reserve(fields, 0);
        assert_eq!(storage.field_capacity(), if fields == 0 { 0 } else { fields.max(8) });
    }
    let mut storage = RecordStorage::new();
    for length in 1_usize..=33 {
        storage.append_field(b"x");
        assert_eq!(storage.byte_capacity(), 64);
        assert_eq!(storage.field_capacity(), length.max(8).next_power_of_two());
        assert_eq!(storage.iter().count(), length);
    }
    for length in 1..=65 {
        let mut storage = RecordStorage::new();
        storage.push_field(&alloc::vec![b'x'; length], MAX_FIELD_OFFSET);
        assert_eq!(storage.byte_capacity(), length.max(64));
        assert_eq!(storage.get(0).unwrap().len(), length);
    }
}

#[test]
fn borrowed_field_references_resolve_binary_empty_and_later_fields_without_crossing_bounds() {
    let fields = [b"".as_slice(), b"\xff\0", b"abcd", b"", b"last"];
    let mut storage = RecordStorage::new();
    for field in fields {
        storage.append_field(field);
    }
    let borrowed = storage.fields_ref();
    for (index, expected) in fields.into_iter().enumerate() {
        assert_eq!(borrowed.get(index), Some(expected));
    }
    for index in [fields.len(), fields.len() + 1, usize::MAX] {
        assert_eq!(borrowed.get(index), None);
    }
}

#[test]
fn in_capacity_null_writes_and_end_reservations_reuse_the_existing_allocation() {
    let mut bits = NullBits::new();
    bits.set(64, true);
    let pointer = bits.heap_ptr();
    // SAFETY: setting bit 64 has allocated a live bitset header.
    let capacity = unsafe { NullBits::word_count(*pointer) };
    for index in 65..=70 {
        bits.set(index, true);
        assert_eq!(bits.heap_ptr(), pointer);
        // SAFETY: the live pointer's header is initialized.
        assert_eq!(unsafe { NullBits::word_count(*bits.heap_ptr()) }, capacity);
    }

    let mut ends = EndOffsets::with_capacity(8);
    ends.push(1);
    let capacity = ends.capacity();
    let pointer = ends.raw_ptr();
    for additional in [0, capacity - ends.len() - 1, capacity - ends.len()] {
        ends.reserve(additional);
        assert_eq!(ends.capacity(), capacity);
        assert_eq!(ends.raw_ptr(), pointer);
        assert_eq!(ends.as_slice(), [1]);
    }
    ends.reserve(capacity - ends.len() + 1);
    assert!(ends.capacity() > capacity);
    assert_eq!(ends.as_slice(), [1]);
}

#[test]
fn raw_storage_owners_release_heap_allocations_after_clone_growth_and_drop() {
    let before = live_allocations();
    {
        let mut bits = NullBits::new();
        bits.set(64, true);
        bits.set(4096, true);
        let mut cloned = bits.clone();
        cloned.clone_from_bits(&bits);
        let mut ends = EndOffsets::with_capacity(2);
        for offset in 0..100 {
            ends.push(offset);
        }
        ends.truncate(3);
        ends.shrink_to_fit();
        let mut record = RecordStorage::new();
        record.append_empty_fields(140);
        record.set_null(100, MAX_FIELD_OFFSET);
        let copied = record.clone();
        assert_eq!(record, copied);
        assert!(live_allocations().0 > before.0);
    }
    assert_eq!(live_allocations(), before);
}

#[test]
fn trimming_mixed_control_bytes_and_heap_nulls_matches_independent_field_trimming() {
    let fields = [
        Some(b"unchanged".as_slice()),
        Some(b"\0control\0"),
        Some(b" \ttrim\r\n"),
        None,
        Some(b"\x0bnot-whitespace\x0b"),
        Some(b"\xffbinary\x80"),
        Some(b""),
        Some(b"\t\n\r\x0c "),
        Some(b" keep space inside "),
    ];
    let mut storage = RecordStorage::new();
    let mut expected = Vec::new();
    for field in fields.into_iter().cycle().take(129) {
        if let Some(field) = field {
            storage.append_field(field);
            let start = field.iter().position(|b| !b.is_ascii_whitespace()).unwrap_or(field.len());
            let end = field.iter().rposition(|b| !b.is_ascii_whitespace()).map_or(start, |i| i + 1);
            expected.push((field[start..end].to_vec(), false));
        } else {
            storage.append_null_field();
            expected.push((Vec::new(), true));
        }
    }
    for _ in 0..2 {
        storage.trim_fields_ascii();
        assert_eq!(storage.len(), expected.len());
        for (index, (bytes, null)) in expected.iter().enumerate() {
            assert_eq!(storage.get(index), Some(bytes.as_slice()), "index={index}");
            assert_eq!(storage.is_null(index), Some(*null), "index={index}");
        }
    }
}

#[test]
fn field_iterator_fold_starts_at_the_remaining_front_and_stops_before_the_consumed_back() {
    let fields = [b"".as_slice(), b"a", b"bc", b"", b"def", b"tail"];
    let mut storage = RecordStorage::new();
    for field in fields {
        storage.append_field(field);
    }
    for front in 0..=fields.len() {
        for back in 0..=fields.len() - front {
            let mut iter = storage.iter();
            for field in &fields[..front] {
                assert_eq!(iter.next(), Some(*field));
            }
            for field in fields[fields.len() - back..].iter().rev() {
                assert_eq!(iter.next_back(), Some(*field));
            }
            let result = iter.fold(vec![b"seed".as_slice()], |mut output, field| {
                output.push(field);
                output
            });
            let mut expected = vec![b"seed".as_slice()];
            expected.extend_from_slice(&fields[front..fields.len() - back]);
            assert_eq!(result, expected);
        }
    }
}

#[test]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
fn null_bit_heap_headers_track_initialized_words_and_drop_resets_the_owner() {
    let mut bits = NullBits::new();
    assert!(bits.is_empty_fast());
    bits.set(2, true);
    assert!(!bits.is_empty_fast());
    bits.set(2, false);
    assert!(bits.is_empty_fast());
    for index in [63, 64, 255, 256, 511, 4096] {
        bits.set(index, true);
        assert!(bits.is_heap());
        // SAFETY: the high index forced a live [capacity, length, words..] allocation.
        unsafe {
            let header = bits.heap_ptr();
            let capacity = NullBits::word_count(*header);
            let len = NullBits::word_count(*header.add(1));
            assert!(capacity > index / 64);
            assert_eq!(len, index / 64 + 1);
        }
        assert!(!bits.is_empty_fast());
    }
    bits.clear();
    assert!(bits.is_empty_fast());
    bits.drop_slow();
    assert_eq!(bits.0, 0);
    assert!(!bits.is_heap());
    assert!(bits.is_empty_fast());
    bits.set(64, true);
    assert!(bits.is_null(64));
}

#[test]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
fn raw_storage_copies_preserve_guards_including_the_zero_byte_case() {
    let source: Vec<_> = (0_u8..=127).map(|byte| byte.wrapping_mul(37)).collect();
    for len in 0..=96 {
        let mut output = [0xa5; 128];
        // SAFETY: disjoint allocations provide `len` readable/writable bytes.
        unsafe {
            crate::bytes::copy_short_nonoverlapping_scalar(source.as_ptr(), output.as_mut_ptr().add(7), len);
        };
        assert_eq!(&output[..7], &[0xa5; 7]);
        assert_eq!(&output[7..7 + len], &source[..len]);
        assert!(output[7 + len..].iter().all(|&byte| byte == 0xa5), "len={len}");
    }
}

fn check_bits(bits: &NullBits, expected: &[bool]) {
    for (index, &value) in expected.iter().enumerate() {
        assert_eq!(bits.is_null(index), value, "NULL index={index}");
    }
}

fn hash(record: &RecordStorage) -> u64 {
    let mut state = DefaultHasher::new();
    record.hash(&mut state);
    state.finish()
}

#[test]
fn record_equality_and_hash_include_boundaries_bytes_and_high_null_indices() {
    let mut baseline = RecordStorage::new();
    baseline.append_field(b"ab");
    baseline.append_field(b"c");
    let mut boundary = RecordStorage::new();
    boundary.append_field(b"a");
    boundary.append_field(b"bc");
    let mut changed_bytes = baseline.clone();
    assert!(changed_bytes.set_field(1, b"d", MAX_FIELD_OFFSET));
    for different in [&boundary, &changed_bytes] {
        assert_ne!(&baseline, different);
        assert_ne!(recorded_hash_inputs(&baseline), recorded_hash_inputs(different));
    }
    let mut located = baseline.clone();
    located.set_location(123..456, 7);
    assert_eq!(baseline, located);
    assert_eq!(hash(&baseline), hash(&located));
    assert_eq!(recorded_hash_inputs(&baseline), recorded_hash_inputs(&located));

    let mut empty = RecordStorage::new();
    empty.append_empty_fields(140);
    let empty_inputs = recorded_hash_inputs(&empty);
    let mut null_63_inputs = Vec::new();
    let mut null_64_inputs = Vec::new();
    for index in [0, 62, 63, 64, 65, 127, 128, 139] {
        let mut null = empty.clone();
        assert!(null.set_null(index, MAX_FIELD_OFFSET));
        assert_ne!(null, empty);
        let null_inputs = recorded_hash_inputs(&null);
        assert_ne!(null_inputs, empty_inputs);
        if index == 63 {
            null_63_inputs = null_inputs.clone();
        } else if index == 64 {
            null_64_inputs = null_inputs.clone();
        }
        let mut copy = RecordStorage::new();
        copy.clone_from(&null);
        assert_eq!(copy, null);
        assert_eq!(hash(&copy), hash(&null));
        assert_eq!(recorded_hash_inputs(&copy), null_inputs);
    }
    assert_ne!(null_63_inputs, null_64_inputs);
}

#[test]
fn null_bits_survive_inline_heap_transitions_cloning_and_truncation() {
    let positions = [0, 1, 30, 31, 32, 61, 62, 63, 64, 65, 127, 128, 255, 256, 511];
    let mut bits = NullBits::new();
    let mut expected = vec![false; 600];
    for index in positions {
        bits.set(index, true);
        expected[index] = true;
        check_bits(&bits, &expected);
    }
    let original = bits.clone();
    for index in positions {
        bits.set(index, false);
        expected[index] = false;
        check_bits(&bits, &expected);
    }
    for cutoff in [0, 1, 31, 62, 63, 64, 65, 127, 128, 129, 256, 512, 600] {
        let mut truncated = original.clone();
        truncated.truncate(cutoff);
        let expected: Vec<_> = (0..600).map(|index| index < cutoff && positions.contains(&index)).collect();
        check_bits(&truncated, &expected);
        truncated.set(511, true);
        for index in cutoff..511 {
            assert!(!truncated.is_null(index), "stale bit after truncate at {cutoff}");
        }
    }
    bits.clear();
    assert!(bits.is_empty_fast());
    check_bits(&bits, &vec![false; 600]);
}

#[test]
fn null_bit_clone_from_replaces_old_words_in_every_storage_shape() {
    for source_positions in [[].as_slice(), [0, 30].as_slice(), [1, 63, 128].as_slice(), [0, 64, 511].as_slice()] {
        for target_positions in [[].as_slice(), [2].as_slice(), [0, 63, 127, 511].as_slice()] {
            let mut source = NullBits::new();
            let mut target = NullBits::new();
            for &index in source_positions {
                source.set(index, true);
            }
            for &index in target_positions {
                target.set(index, true);
            }
            target.clone_from_bits(&source);
            let expected: Vec<_> = (0..600).map(|index| source_positions.contains(&index)).collect();
            check_bits(&target, &expected);
            source.clear();
            check_bits(&target, &expected);
        }
    }
}

#[test]
fn wide_record_nulls_remain_distinct_from_empty_fields_after_edits() {
    let mut storage = RecordStorage::new();
    let mut expected = Vec::new();
    for index in 0..140 {
        if [0, 62, 63, 64, 65, 127, 128, 139].contains(&index) {
            storage.append_null_field();
            expected.push((Vec::new(), true));
        } else {
            let field = if index % 7 == 0 { b"".as_slice() } else { b"abc" };
            storage.append_field(field);
            expected.push((field.to_vec(), false));
        }
    }
    for (index, replacement) in [(0, b"longer".as_slice()), (64, b""), (128, b"x")] {
        assert!(storage.set_field(index, replacement, MAX_FIELD_OFFSET));
        expected[index] = (replacement.to_vec(), false);
    }
    let mut clone = RecordStorage::new();
    clone.append_null_field();
    clone.clone_from(&storage);
    assert_eq!(clone, storage);
    assert_eq!(hash(&clone), hash(&storage));
    storage.truncate(65);
    storage.append_empty_fields(75);
    for (index, (bytes, null)) in expected.iter().enumerate() {
        assert_eq!(clone.get(index), Some(bytes.as_slice()));
        assert_eq!(clone.is_null(index), Some(*null));
        if index < 65 {
            assert_eq!(storage.get(index), Some(bytes.as_slice()));
            assert_eq!(storage.is_null(index), Some(*null));
        } else {
            assert_eq!(storage.get(index), Some(b"".as_slice()));
            assert_eq!(storage.is_null(index), Some(false));
        }
    }
    clone.clear();
    clone.append_empty_fields(140);
    assert_eq!(clone, {
        let mut empty = RecordStorage::new();
        empty.append_empty_fields(140);
        empty
    });
}

#[test]
fn sparse_null_bits_reuse_cleared_words_and_grow_past_existing_capacity() {
    let mut bits = NullBits::new();
    for high in [63, 255, 256, 511, 512, 2048] {
        bits.set(2, true);
        bits.set(high, true);
        bits.set(high + 4096, false);
        let expected: Vec<_> = (0..2200).map(|i| i == 2 || i == high).collect();
        check_bits(&bits, &expected);
        bits.clear();
        bits.set(high + 1, true);
        check_bits(&bits, &(0..2200).map(|i| i == high + 1).collect::<Vec<_>>());
        bits.truncate(1);
        bits.set(high + 2, true);
        check_bits(&bits, &(0..2200).map(|i| i == high + 2).collect::<Vec<_>>());
        bits.clear();
    }
}

#[test]
fn null_bit_clones_handle_empty_heap_sources_and_destination_growth() {
    let mut source = NullBits::new();
    source.set(2048, true);
    for clear in [true, false] {
        if clear {
            source.clear();
        } else {
            source.set(2048, true);
            source.set(64, true);
        }
        let cloned = source.clone();
        let mut destination = NullBits::new();
        destination.set(63, true);
        destination.clone_from_bits(&source);
        source.set(2049, true);
        for i in 0..2100 {
            let expected = !clear && (i == 64 || i == 2048);
            assert_eq!(cloned.is_null(i), expected);
            assert_eq!(destination.is_null(i), expected);
        }
        source.clear();
    }
}

#[test]
fn empty_null_detection_handles_inline_boundary_and_recycled_heap_bits() {
    for recycled in [false, true] {
        for count in [0, 1, 62, 63, 64, 65, 129] {
            for all_nonempty in [true, false] {
                let before = live_allocations();
                let mut storage = RecordStorage::new();
                if recycled {
                    storage.append_empty_fields(600);
                    storage.mark_empty_null_fields();
                    storage.clear();
                }
                for i in 0..count {
                    storage.append_field(if all_nonempty || i % 3 == 1 { b"x" } else { b"" });
                }
                storage.mark_empty_null_fields();
                assert_eq!(storage.null_aware(), !all_nonempty && count > 0);
                for i in 0..count {
                    assert_eq!(storage.is_null(i), Some(!all_nonempty && i % 3 != 1));
                }
                storage.append_field(b"after");
                assert_eq!(storage.is_null(count), Some(false));
                drop(storage);
                assert_eq!(live_allocations(), before);
            }
        }
    }
}

#[test]
fn null_marker_compaction_preserves_following_fields_and_empty_non_nulls() {
    let mut storage = RecordStorage::new();
    let fields = [b"\\N".as_slice(), b"left", b"", b"\\N", b"right", b"\\N"];
    for _ in 0..24 {
        for field in fields {
            storage.append_field(field);
        }
    }
    let mut visited = Vec::new();
    storage.mark_null_fields(|field| {
        visited.push(field.to_vec());
        field == b"\\N"
    });
    assert_eq!(visited, fields.repeat(24));
    for i in 0..storage.len() {
        let field = fields[i % fields.len()];
        assert_eq!(storage.is_null(i), Some(field == b"\\N"));
        assert_eq!(storage.get(i), Some(if field == b"\\N" { b"" } else { field }));
    }
    assert_eq!(storage.bytes(), b"leftright".repeat(24));
}

#[test]
fn mark_null_fields_preserves_valid_storage_when_callback_panics() {
    let mut storage = RecordStorage::new();
    for field in [b"\\N".as_slice(), b"keep", b"boom", b"tail"] {
        storage.append_field(field);
    }
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        storage.mark_null_fields(|field| {
            assert!(field != b"boom", "simulated callback panic");
            field == b"\\N"
        });
    }));
    assert!(result.is_err());
    assert!(storage.null_aware());
    assert_eq!(storage.len(), 4);
    assert_eq!(storage.is_null(0), Some(true));
    assert_eq!(storage.get(0), Some(b"".as_slice()));
    assert_eq!(storage.is_null(1), Some(false));
    assert_eq!(storage.get(1), Some(b"keep".as_slice()));
    assert_eq!(storage.is_null(2), Some(false));
    assert_eq!(storage.get(2), Some(b"boom".as_slice()));
    assert_eq!(storage.is_null(3), Some(false));
    assert_eq!(storage.get(3), Some(b"tail".as_slice()));
    assert_eq!(storage.bytes(), b"keepboomtail");
}

#[test]
fn ascii_trimming_compacts_overlapping_short_fields_without_changing_nulls() {
    for len in 0..=33 {
        let mut storage = RecordStorage::new();
        storage.append_field(b"unchanged");
        let payload: Vec<_> = (0..len).map(|i| b'a' + (i % 26)).collect();
        let mut padded = b" \t\r\n".to_vec();
        padded.extend_from_slice(&payload);
        padded.extend_from_slice(b"\x0c ");
        storage.append_field(&padded);
        storage.append_null_field();
        storage.append_field(b" \t\r\n\x0c");
        storage.append_field(b"\0 binary \xff");
        storage.append_field(b"last ");
        storage.trim_fields_ascii();
        let expected = [b"unchanged".as_slice(), &payload, b"", b"", b"\0 binary \xff", b"last"];
        assert_eq!(storage.iter().collect::<Vec<_>>(), expected);
        assert_eq!(storage.is_null(2), Some(true));
        assert_eq!(storage.is_null(3), Some(false));
        storage.trim_fields_ascii();
        assert_eq!(storage.iter().collect::<Vec<_>>(), expected);
    }
}

#[test]
fn field_length_limits_use_individual_lengths_after_compaction_and_truncation() {
    for longest_index in 0..5 {
        let mut storage = RecordStorage::new();
        for i in 0..5 {
            storage.append_field(if i == longest_index { b"12345" } else { b"12" });
        }
        for limit in 0..=6 {
            assert_eq!(storage.any_field_longer_than(limit), limit < 5);
        }
        storage.truncate(longest_index);
        assert!(!storage.any_field_longer_than(2));
        assert_eq!(storage.any_field_longer_than(1), longest_index != 0);
    }
}

#[test]
fn equal_length_field_replacements_copy_every_byte_and_preserve_neighbors() {
    for len in 0..=65_u8 {
        let replacement: Vec<_> = (0..len).map(|i| i.wrapping_mul(37)).collect();
        let mut storage = RecordStorage::new();
        storage.append_field(b"before");
        storage.append_field(&vec![b'x'; usize::from(len)]);
        storage.append_field(b"after");
        assert_eq!(storage.try_set_field_equal(1, &replacement), Some(true));
        assert_eq!(storage.get(0), Some(b"before".as_slice()));
        assert_eq!(storage.get(1), Some(replacement.as_slice()));
        assert_eq!(storage.get(2), Some(b"after".as_slice()));
        assert_eq!(storage.try_set_field_equal(1, &vec![b'z'; usize::from(len) + 1]), Some(false));
        assert_eq!(storage.get(1), Some(replacement.as_slice()));
    }
}

#[test]
fn cloning_empty_records_replaces_field_count_null_flags_and_text_validity_before_reuse() {
    for null_aware in [false, true] {
        let mut source = RecordStorage::new();
        source.set_null_aware(null_aware);
        source.set_location(19..29, 7);
        for target_fields in [0, 1, 80] {
            let mut target = RecordStorage::new();
            for _ in 0..target_fields {
                target.append_null_field();
            }

            target.append_field("é".as_bytes());
            target.clone_from(&source);
            assert_eq!(target.iter().collect::<Vec<_>>(), Vec::<&[u8]>::new());
            assert_eq!(target.get(0), None);
            assert_eq!(target.bytes(), []);
            assert_eq!(target.null_aware(), null_aware);
            assert!(target.is_ascii_certified());
            assert_eq!(target.byte_range(), 19..29);
            assert_eq!(target.index(), 7);
            target.append_empty_fields(80);
            target.append_field(b"\xff");
            for i in 0..81 {
                assert_eq!(target.is_null(i), Some(false));
            }
            assert!(!target.is_ascii_certified());
            let (_, error) = crate::storage::Utf8RecordStorage::try_from_storage(target)
                .expect_err("new invalid bytes must not inherit the empty ASCII certification");
            assert!(matches!(error, crate::storage::Utf8RecordError::InvalidField { index: 80, .. }));
        }
    }
}

#[test]
fn debug_null_words_and_end_offsets_reflect_inline_heap_and_cleared_states() {
    let mut bits = NullBits::new();
    assert!(bits.is_empty_fast());
    _ = alloc::format!("{bits:?}");
    bits.set(0, true);
    bits.set(2, true);
    assert!(bits.is_null(0));
    assert!(!bits.is_null(1));
    assert!(bits.is_null(2));
    assert!(!bits.is_heap());
    _ = alloc::format!("{bits:?}");
    bits.set(65, true);
    assert!(bits.is_heap());
    assert!(bits.is_null(0));
    assert!(bits.is_null(2));
    assert!(!bits.is_null(64));
    assert!(bits.is_null(65));
    _ = alloc::format!("{bits:?}");
    bits.clear();
    assert!(bits.is_empty_fast());
    assert!(!bits.is_null(0));
    assert!(!bits.is_null(2));
    assert!(!bits.is_null(65));
    _ = alloc::format!("{bits:?}");

    let mut ends = EndOffsets::new();
    assert_eq!(ends.as_slice(), []);
    _ = alloc::format!("{ends:?}");
    for end in [0, 3, 3, 9] {
        ends.push(end);
    }
    assert_eq!(ends.as_slice(), [0, 3, 3, 9]);
    _ = alloc::format!("{ends:?}");
}

#[test]
fn end_offset_growth_shrink_and_reuse_preserve_flags_sentinel_and_initialized_values() {
    for capacity in [0, 1, 7, 8, 9, 64] {
        let mut ends = EndOffsets::with_capacity(capacity);
        ends.set_null_aware(true);
        ends.set_all_ascii(false);
        for i in 0..=capacity + 2 {
            ends.push(i * 3);
            assert!(ends.capacity() >= ends.len());
            assert!(ends.null_aware());
            assert!(!ends.all_ascii());
            // SAFETY: every push has allocated the leading sentinel.
            assert_eq!(unsafe { *ends.raw_ptr() }, 0);
        }
        ends.as_mut_slice()[1] = 77;
        let expected = ends.as_slice().to_vec();
        ends.reserve(ends.capacity() + 1);
        assert_eq!(ends.as_slice(), expected);
        ends.truncate(usize::MAX);
        assert_eq!(ends.as_slice(), expected);
        ends.truncate(2);
        ends.shrink_to_fit();
        assert_eq!(ends.capacity(), 2);
        assert_eq!(ends.as_slice(), [0, 77]);
        assert!(ends.null_aware());
        assert!(!ends.all_ascii());
        ends.clear();
        ends.shrink_to_fit();
        assert_eq!(ends.capacity(), 0);
        assert!(ends.null_aware());
        assert!(!ends.all_ascii());
        ends.push(19);
        assert_eq!(ends.as_slice(), [19]);
        // SAFETY: the previous push allocated the sentinel again.
        assert_eq!(unsafe { *ends.raw_ptr() }, 0);
    }
}

#[test]
fn offset_cloning_replaces_flags_across_empty_and_growing_destination_allocations() {
    for fields in [0, 1, 9, 70] {
        let mut source = EndOffsets::new();
        source.set_null_aware(true);
        source.set_all_ascii(false);
        for i in 0..fields {
            source.push(i * 7);
        }
        let clone = source.clone();
        assert_eq!(clone.as_slice(), source.as_slice());
        assert!(clone.null_aware());
        assert!(!clone.all_ascii());
        for old_count in [0, 1, 100] {
            let mut destination = EndOffsets::new();
            for i in 0..old_count {
                destination.push(i);
            }
            destination.clone_from_offsets(&source);
            assert_eq!(destination.as_slice(), source.as_slice());
            assert!(destination.null_aware());
            assert!(!destination.all_ascii());
            destination.push(999);
            assert_eq!(destination.as_slice().last(), Some(&999));
            assert_eq!(&destination.as_slice()[..fields], source.as_slice());
        }
    }
}

#[test]
fn reclaim_obeys_strict_excess_boundary_and_retains_live_bytes_and_flags() {
    let floor = FLOOR;
    let factor = EXCESS_FACTOR;
    for live in [0, 1, floor - 1, floor, floor + 1] {
        let keep = live.max(floor);
        for capacity in [floor * factor, keep * factor, keep * factor + 1] {
            let mut ends = EndOffsets::with_capacity(capacity);
            ends.set_null_aware(true);
            ends.set_all_ascii(false);
            for i in 0..live {
                ends.push(i);
            }
            let expected: Vec<_> = (0..live).collect();
            ends.reclaim();
            let reclaimed = capacity > floor * factor && (capacity - 1) / factor >= keep;
            assert_eq!(ends.capacity(), if reclaimed { keep } else { capacity });
            assert_eq!(ends.as_slice(), expected);
            assert!(ends.null_aware());
            assert!(!ends.all_ascii());
            let mut bytes = Vec::with_capacity(capacity);
            bytes.extend((0..live).map(|i| u8::try_from(i % 251).expect("remainder fits in u8")));
            let before = bytes.clone();
            let actual_capacity = bytes.capacity();
            super::RecordStorage::reclaim_buffer(&mut bytes);
            let reclaimed = actual_capacity > floor * factor && (actual_capacity - 1) / factor >= keep;
            assert_eq!(bytes.capacity(), if reclaimed { keep } else { actual_capacity });
            assert_eq!(bytes, before);
        }
    }
}

#[test]
fn storage_reservation_and_truncation_preserve_uncommitted_suffixes_and_null_bits() {
    let mut storage = RecordStorage::new();
    storage.append_field(b"first");
    storage.append_null_field();
    storage.append_field(b"last");
    storage.reserve(100, 200);
    assert!(storage.ends.capacity() >= 103);
    assert!(storage.bytes.capacity() >= 209);
    let fields_capacity = storage.ends.capacity();
    let bytes_capacity = storage.bytes.capacity();
    storage.reserve_storage(fields_capacity + 1, bytes_capacity + 1);
    assert!(storage.ends.capacity() > fields_capacity);
    assert!(storage.bytes.capacity() > bytes_capacity);
    storage.truncate_storage(2, 7);
    assert_eq!(storage.iter().collect::<Vec<_>>(), [b"first".as_slice(), b""]);
    assert_eq!(storage.bytes(), b"firstla");
    assert_eq!(storage.is_null(1), Some(true));
    storage.append_bytes(b"ter");
    assert_eq!(storage.try_finish_field(MAX_FIELD_OFFSET), Ok(()));
    assert_eq!(storage.get(2), Some(b"later".as_slice()));
    assert_eq!(storage.is_null(2), Some(false));
    storage.truncate_storage(0, 0);
    assert!(storage.is_ascii_certified());
    storage.append_empty_fields(3);
    assert_eq!(storage.is_null(1), Some(false));
}

#[test]
fn storage_truncation_rejects_lost_live_bytes_or_growing_counts_without_modification() {
    for (fields, bytes) in [(3, 6), (1, 7), (2, 5)] {
        let mut storage = RecordStorage::new();
        storage.append_field(b"abc");
        storage.append_field(b"def");
        let before = storage.clone();
        let result = panic::catch_unwind(AssertUnwindSafe(|| {
            storage.truncate_storage(fields, bytes);
        }));
        assert!(result.is_err());
        assert_eq!(storage, before);
    }
}

#[test]
fn record_storage_and_field_iter_debug_omit_raw_bytes() {
    let mut storage = RecordStorage::new();
    storage.append_field(b"SECRET_STORAGE_XYZ");
    storage.append_field(b"tail");
    storage.set_location(10..33, 4);

    let storage_debug = alloc::format!("{storage:?}");
    assert!(storage_debug.contains("RecordStorage"));
    assert!(storage_debug.contains("len: 2"));
    assert!(storage_debug.contains("bytes_len: 22"));
    assert!(storage_debug.contains("index: 4"));
    assert!(!storage_debug.contains("SECRET_STORAGE_XYZ"));
    assert!(!storage_debug.contains("83, 69, 67"));

    let mut iter = storage.iter();
    assert_eq!(iter.next(), Some(b"SECRET_STORAGE_XYZ".as_slice()));
    let iter_debug = alloc::format!("{iter:?}");
    assert!(iter_debug.contains("FieldIter"));
    assert!(iter_debug.contains("remaining: 1"));
    assert!(iter_debug.contains("bytes_len: 22"));
    assert!(!iter_debug.contains("SECRET_STORAGE_XYZ"));
    assert!(!iter_debug.contains("83, 69, 67"));
}

#[test]
fn encode_end_bounded_reports_attempted_offset_and_custom_bound() {
    let err = crate::storage::encode_end_bounded(17, false, 16).expect_err("offset exceeds custom bound");
    assert_eq!(err.offset(), 17);
    assert_eq!(err.max_offset(), 16);
    assert!(alloc::format!("{err}").contains("field offset 17 exceeds effective max_offset bound 16"));
}

#[test]
fn encode_end_bounded_clamps_bound_to_max_field_offset() {
    let err = crate::storage::encode_end_bounded(MAX_FIELD_OFFSET + 1, false, usize::MAX)
        .expect_err("offset above MAX_FIELD_OFFSET must fail even when max_offset is usize::MAX");
    assert_eq!(err.offset(), MAX_FIELD_OFFSET + 1);
    assert_eq!(err.max_offset(), MAX_FIELD_OFFSET);
    assert!(alloc::format!("{err}").contains("exceeds effective max_offset bound"));
}
