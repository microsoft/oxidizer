// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use alloc::vec;

use super::*;

#[test]
fn packed_materialization_reserves_the_entire_table_and_shrinks_unused_endpoints() {
    let fields = vec![b"abc".as_slice(); 33];
    let (input, mut storage) = plain_storage(&fields);
    storage.plain_ends.reserve(100);
    storage.shrink_to(0);
    assert!(storage.capacity() <= fields.len() + 1);
    let spans = storage.spans_mut();
    assert_eq!(spans.len(), fields.len());
    assert!(spans.capacity() <= fields.len());
    assert_eq!(storage.resolved(&input).fields().collect::<Vec<_>>(), fields);
}

#[test]
fn beginning_again_clears_packed_nulls_before_a_new_record_is_materialized() {
    let (input, mut storage) = plain_storage(&[b"".as_slice(), b"abc"]);
    storage.mark_input_nulls_empty();
    assert_eq!(storage.plain_nulls, 1);
    assert!(storage.begin(&input, input.len()));
    assert_eq!(storage.plain_nulls, 0);
    assert_eq!(storage.len(), 0);
    assert!(storage.try_push_input_bounded(7..10, false, 1, 3));
    assert_eq!(storage.resolved(&input).get_entry(0), Some((b"abc".as_slice(), false)));
}

#[test]
fn packed_null_iteration_clears_its_bitmap_immediately_on_nth_exhaustion() {
    for skip in [2, 3, usize::MAX] {
        let mut iter = ResolvedNullIter::Plain { remaining: 2, nulls: 3 };
        assert_eq!(iter.nth(skip), None);
        assert!(matches!(iter, ResolvedNullIter::Plain { remaining: 0, nulls: 0 }));
        assert_eq!(iter.next(), None);
        assert_eq!(iter.size_hint(), (0, Some(0)));
    }
}

#[test]
fn span_folds_visit_each_packed_or_materialized_field_exactly_once() {
    let fields = [b"a".as_slice(), b"bc", b"def"];
    let (input, mut storage) = plain_storage(&fields);
    for materialized in [false, true] {
        if materialized {
            _ = storage.spans_mut();
        }
        let count = storage.resolved(&input).fields().fold(0_usize, |index, field| {
            assert_eq!(fields.get(index).copied(), Some(field));
            index + 1
        });
        assert_eq!(count, fields.len());
    }
}

#[test]
fn packed_mysql_scan_finds_a_marker_only_in_the_last_field() {
    for preceding in [0, 1, 63, 64, 65, 127] {
        let mut fields = vec![b"x".as_slice(); preceding];
        fields.push(b"\\N");
        let (input, mut storage) = plain_storage(&fields);
        storage.mark_input_nulls_mysql(&input);
        let mut expected = vec![(b"x".as_slice(), false); preceding];
        expected.push((b"".as_slice(), true));
        check_resolved(storage.resolved(&input), &expected);
    }
}

#[test]
fn packed_span_values_do_not_repeat_low_null_bits_in_high_fields() {
    let mut fields = vec![b"abc".as_slice(); 140];
    fields[0] = b"";
    fields[63] = b"";
    let (input, mut storage) = plain_storage(&fields);
    storage.mark_input_nulls_empty();
    let mut start = input.len() - fields.iter().map(|field| field.len() + 1).sum::<usize>();
    let expected: Vec<_> = fields
        .iter()
        .map(|field| {
            let end = start + field.len();
            let span = if field.is_empty() {
                Span::from_valid_null(Source::Input, start)
            } else {
                Span::from_valid_range(Source::Input, start..end, false)
            };
            start = end + 1;
            span
        })
        .collect();
    assert_eq!(storage.iter().collect::<Vec<_>>(), expected);
    assert_eq!(storage.iter().size_hint(), (140, Some(140)));
    check_resolved(
        storage.resolved(&input),
        &fields.iter().map(|&field| (field, field.is_empty())).collect::<Vec<_>>(),
    );
}

#[test]
fn mysql_nulls_require_both_marker_bytes_and_eligible_unquoted_input_spans() {
    let fields = [b"\\x".as_slice(), b"xN", b"xx", b"\\N", b"\\", b"N", b"", b"\\\\N"];
    for include_null in [false, true] {
        let fields = if include_null { &fields[..] } else { &fields[..3] };
        let (input, mut storage) = plain_storage(fields);
        storage.mark_input_nulls_mysql(&input);
        assert_eq!(storage.plain_ends.is_empty(), include_null);
        let expected: Vec<_> = fields
            .iter()
            .map(|&field| if field == b"\\N" { (b"".as_slice(), true) } else { (field, false) })
            .collect();
        check_resolved(storage.resolved(&input), &expected);
    }
    let input = b"\\N";
    let mut storage = SpanStorage::with_capacity(0);
    assert!(storage.begin(input, input.len()));
    assert!(storage.try_push_input_bounded(0..2, true, 6, 2));
    storage.scratch_extend_from_slice(b"\\N");
    assert!(storage.try_push_scratch_bounded(0..2, false, 6, 2));
    assert!(storage.try_push_input_bounded(0..0, true, 6, 2));
    assert!(storage.try_push_scratch_bounded(0..0, false, 6, 2));
    assert!(storage.try_push_input_bounded(0..0, false, 6, 2));
    storage.mark_input_nulls_mysql(input);
    storage.mark_input_nulls_empty();
    check_resolved(
        storage.resolved(input),
        &[(b"\\N", false), (b"\\N", false), (b"", false), (b"", false), (b"", true)],
    );
}

#[test]
fn span_lookup_checks_external_input_bounds_and_preserves_exact_end_offsets() {
    let (input, mut storage) = plain_storage(&[b"abc", b"tail"]);
    for materialized in [false, true] {
        if materialized {
            _ = storage.spans_mut();
        }
        assert_eq!(storage.get(&input[..9], 0), Some(b"abc".as_slice()));
        assert_eq!(storage.get(&input[..8], 0), None);
        assert_eq!(storage.get(&input[..13], 1), None);
        assert_eq!(storage.get(&input[..14], 1), Some(b"tail".as_slice()));
        let source = storage.resolved(&input).into_source();
        assert_eq!(source.get(2), None);
        assert_eq!(source.get(usize::MAX), None);
    }
    let mut list = SpanSet::with_capacity(2);
    list.push(Source::Input, 0..1, false);
    list.push(Source::Scratch, 2..4, true);
    assert_eq!(list.get(1).map(|span| span.source()), Some(Source::Scratch));
    assert_eq!(list.get(2), None);
    let mut owned = RecordStorage::new();
    owned.append_field(b"ab");
    owned.append_empty_fields(1);
    let source = ResolvedSource::from_record(&owned);
    assert_eq!(source.fast_len, owned.len());
    assert_eq!(source.slow_len, 0);
    assert_eq!(source.get(0), Some(b"ab".as_slice()));
    assert_eq!(source.get(1), Some(b"".as_slice()));
    assert_eq!(source.get(2), None);
    assert_eq!(source.get(usize::MAX), None);
    let empty = RecordStorage::new();
    let source = ResolvedSource::from_record(&empty);
    assert_eq!((source.fast_len, source.slow_len), (0, 0));
    assert_eq!(source.get(0), None);
}

#[test]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
fn raw_span_copies_leave_every_byte_outside_the_field_untouched() {
    let source: Vec<_> = (0_u8..=127).map(|byte| byte.wrapping_mul(37)).collect();
    for len in 0..=96 {
        let mut output = [0xa5; 128];
        // SAFETY: disjoint allocations provide `len` readable/writable bytes.
        unsafe { crate::bytes::copy_short_nonoverlapping_scalar(source.as_ptr(), output.as_mut_ptr().add(7), len) };
        assert_eq!(&output[..7], &[0xa5; 7]);
        assert_eq!(&output[7..7 + len], &source[..len]);
        assert!(output[7 + len..].iter().all(|&byte| byte == 0xa5), "len={len}");
    }
}

fn plain_storage(fields: &[&[u8]]) -> (Vec<u8>, SpanStorage) {
    let mut input = b"prefix".to_vec();
    let mut ends = vec![input.len() - 1];
    for field in fields {
        input.extend_from_slice(field);
        ends.push(input.len());
        input.push(b',');
    }
    let mut storage = SpanStorage::with_capacity(0);
    assert!(storage.begin(&input, Span::MAX_OFFSET));
    // The packed form is also populated by the plain-record kernels.
    storage.plain_ends.extend(ends);
    (input, storage)
}

fn check_resolved(resolved: ResolvedSpans<'_>, expected: &[(&[u8], bool)]) {
    assert_eq!(resolved.len(), expected.len());
    assert_eq!(
        resolved.fields().collect::<Vec<_>>(),
        expected.iter().map(|&(field, _)| field).collect::<Vec<_>>()
    );
    assert_eq!(
        resolved.nulls().collect::<Vec<_>>(),
        expected.iter().map(|&(_, null)| null).collect::<Vec<_>>()
    );
    for (index, &(bytes, null)) in expected.iter().enumerate() {
        assert_eq!(resolved.get(index), Some(bytes));
        assert_eq!(resolved.get_entry(index), Some((bytes, null)));
        assert_eq!(resolved.is_null(index), Some(null));
        assert_eq!(resolved.field_is_null(index), null);
        assert_eq!(resolved.into_source().get(index), Some(bytes));
    }
    assert_eq!(resolved.get(expected.len()), None);
    assert_eq!(resolved.get_entry(expected.len()), None);
    assert_eq!(resolved.is_null(expected.len()), None);
    assert_eq!(resolved.source(expected.len()), None);
    assert_eq!(resolved.into_source().get(expected.len()), None);
    assert_eq!(resolved.into_source().get(usize::MAX), None);
    for skip in [0, 1, 62, 63, 64, 65, expected.len(), usize::MAX] {
        let mut fields = resolved.fields();
        assert_eq!(fields.nth(skip), expected.get(skip).map(|&(field, _)| field));
        let remaining = expected.len().saturating_sub(skip.saturating_add(1));
        assert_eq!(fields.size_hint(), (remaining, Some(remaining)));
        let rest = &expected[expected.len() - remaining..];
        assert_eq!(fields.collect::<Vec<_>>(), rest.iter().map(|&(field, _)| field).collect::<Vec<_>>());
        let mut nulls = resolved.nulls();
        assert_eq!(nulls.nth(skip), expected.get(skip).map(|&(_, null)| null));
        assert_eq!(nulls.size_hint(), (remaining, Some(remaining)));
        assert_eq!(nulls.collect::<Vec<_>>(), rest.iter().map(|&(_, null)| null).collect::<Vec<_>>());
    }
    let mut output = RecordStorage::new();
    output.append_null_field();
    output.append_field(b"stale");
    resolved.copy_into_storage(&mut output, 0);
    assert_eq!(output.len(), expected.len());
    for (index, &(bytes, null)) in expected.iter().enumerate() {
        assert_eq!(output.get(index), Some(bytes));
        assert_eq!(output.is_null(index), Some(null));
    }
}

#[test]
fn packed_nulls_materialize_and_copy_without_losing_high_fields() {
    for empty_positions in [vec![], vec![0, 1, 62, 63], vec![0, 63, 64, 65, 127, 128, 139]] {
        let fields: Vec<&[u8]> = (0..140)
            .map(|index| if empty_positions.contains(&index) { b"".as_slice() } else { b"abc" })
            .collect();
        let (input, mut storage) = plain_storage(&fields);
        storage.mark_input_nulls_empty();
        let mut expected: Vec<_> = fields.iter().map(|&field| (field, field.is_empty())).collect();
        check_resolved(storage.resolved(&input), &expected);
        storage.scratch_extend_unescaped_single(b"a", b'"', b"b");
        assert!(storage.try_push_scratch_bounded(0..3, true, 141, 3));
        expected.push((b"a\"b", false));
        check_resolved(storage.resolved(&input), &expected);
        assert_eq!(storage.resolved(&input).source(140), Some(Source::Scratch));
        for (span, &(bytes, null)) in storage.iter().zip(&expected) {
            assert_eq!(span.is_null(), null);
            assert_eq!(span.range().len(), bytes.len());
        }
        storage.clear_spans();
        assert_eq!(storage.scratch_len(), 3);
        assert_eq!(storage.len(), 0);
        assert!(storage.try_push_scratch_bounded(0..3, true, 1, 3));
        assert_eq!(storage.get(&input, 0), Some(b"a\"b".as_slice()));
        storage.clear();
        assert_eq!(storage.scratch_len(), 0);
        assert_eq!(storage.len(), 0);
    }
}

#[test]
fn packed_mysql_nulls_compact_bytes_but_preserve_other_sources() {
    let fields = [b"\\N".as_slice(), b"x", b"\\\\N", b"", b"\\N"];
    let (input, mut storage) = plain_storage(&fields);
    storage.mark_input_nulls_mysql(&input);
    check_resolved(
        storage.resolved(&input),
        &[(b"", true), (b"x", false), (b"\\\\N", false), (b"", false), (b"", true)],
    );
    assert!(storage.begin(&input, input.len()));
    assert!(storage.try_push_input_bounded(6..8, true, 2, 2));
    storage.scratch_extend_from_slice(b"\\N");
    assert!(storage.try_push_scratch_bounded(0..2, false, 2, 2));
    storage.mark_input_nulls_mysql(&input);
    check_resolved(storage.resolved(&input), &[(b"\\N", false), (b"\\N", false)]);
}

#[test]
fn scratch_unescape_append_preserves_every_prefix_and_suffix_boundary() {
    for prefix_len in [0, 1, 7, 8, 15, 16, 31, 32, 33] {
        for suffix_len in [0, 1, 7, 8, 15, 16, 31, 32, 33] {
            let prefix = vec![b'p'; prefix_len];
            let suffix = vec![b's'; suffix_len];
            let mut storage = SpanStorage::with_capacity(0);
            storage.scratch_extend_from_slice(b"old");
            storage.scratch_extend_unescaped_single(&prefix, b'"', &suffix);
            let mut expected = b"old".to_vec();
            expected.extend(prefix);
            expected.push(b'"');
            expected.extend(suffix);
            assert_eq!(storage.scratch, expected);
        }
    }
}

#[test]
fn packed_and_materialized_iterators_support_interleaved_ends_and_remaining_folds() {
    let fields = [b"".as_slice(), b"a", b"bc", b"", b"def", b"tail"];
    for materialize in [false, true] {
        let (input, mut storage) = plain_storage(&fields);
        storage.mark_input_nulls_empty();
        if materialize {
            _ = storage.spans_mut();
        }
        let resolved = storage.resolved(&input);
        for (i, &field) in fields.iter().enumerate() {
            assert_eq!(storage.get(&input, i), Some(field));
        }
        assert_eq!(storage.get(&input, fields.len()), None);
        let mut iter = resolved.fields();
        assert_eq!(iter.next_back(), Some(fields[5]));
        assert_eq!(iter.next(), Some(fields[0]));
        assert_eq!(iter.next_back(), Some(fields[4]));
        assert_eq!(iter.size_hint(), (3, Some(3)));
        let remaining = iter.fold(Vec::new(), |mut acc, bytes| {
            acc.push(bytes);
            acc
        });
        assert_eq!(remaining, fields[1..4]);
        let mut iter = resolved.fields();
        for field in fields.iter().rev() {
            assert_eq!(iter.next_back(), Some(*field));
        }
        assert_eq!(iter.next(), None);
        assert_eq!(iter.next_back(), None);
        let mut spans = resolved.span_iter();
        for (i, field) in fields.iter().enumerate() {
            assert_eq!(spans.size_hint(), (fields.len() - i, Some(fields.len() - i)));
            let span = spans.next().expect("field span");
            assert_eq!(&input[span.range()], *field);
            assert_eq!(span.is_null(), field.is_empty());
        }
        assert_eq!(spans.next(), None);
        assert_eq!(spans.size_hint(), (0, Some(0)));
    }
}

#[test]
fn mixed_span_sources_trim_and_mark_only_eligible_input_fields() {
    let input = b"  value  , NULL ,NULL, tail ";
    let mut storage = SpanStorage::with_capacity(0);
    assert!(storage.begin(input, input.len()));
    assert!(storage.try_push_input_bounded(0..9, false, 5, 9));
    assert!(storage.try_push_input_bounded(10..16, false, 5, 9));
    assert!(storage.try_push_input_bounded(17..21, true, 5, 9));
    storage.scratch_extend_from_slice(b" NULL ");
    assert!(storage.try_push_scratch_bounded(0..6, false, 5, 9));
    storage.push_null(input.len());
    storage.trim_ascii_where(input, |quoted| !quoted);
    let mut seen = Vec::new();
    storage.mark_input_nulls(input, |bytes| {
        seen.push(bytes.to_vec());
        bytes == b"NULL"
    });
    assert_eq!(seen, [b"value".to_vec(), b"NULL".to_vec(), b"".to_vec()]);
    check_resolved(
        storage.resolved(input),
        &[(b"value", false), (b"", true), (b"NULL", false), (b"NULL", false), (b"", true)],
    );
    assert_eq!(storage.resolved(input).source(3), Some(Source::Scratch));
}

#[test]
fn bounded_span_rejections_preserve_prior_fields_at_exact_limits() {
    let input = b"abcdefgh";
    let mut storage = SpanStorage::with_capacity(0);
    assert!(storage.begin(input, input.len()));
    storage.scratch_extend_from_slice(b"scratch");
    for scratch in [false, true] {
        storage.clear_spans();
        let push = |storage: &mut SpanStorage, range, fields, bytes| {
            if scratch {
                storage.try_push_scratch_bounded(range, false, fields, bytes)
            } else {
                storage.try_push_input_bounded(range, false, fields, bytes)
            }
        };
        assert!(push(&mut storage, 1..4, 2, 3));
        for (range, fields, bytes) in [(0..1, 1, 3), (0..4, 2, 3), (0..9, 2, 9)] {
            assert!(!push(&mut storage, range, fields, bytes));
            assert_eq!(storage.len(), 1);
        }
        assert!(push(&mut storage, 4..4, 2, 0));
        let expected = if scratch { b"cra".as_slice() } else { b"bcd" };
        assert_eq!(storage.get(input, 0), Some(expected));
        assert_eq!(storage.get(input, 1), Some(b"".as_slice()));
    }
}

#[test]
fn span_copying_handles_every_short_length_in_both_representations_and_capacity_paths() {
    let owned: Vec<Vec<u8>> = (0..=65_u8)
        .map(|len| (0..len).map(|i| i.wrapping_mul(37).wrapping_add(len)).collect())
        .collect();
    let fields: Vec<&[u8]> = owned.iter().map(Vec::as_slice).collect();
    for materialize in [false, true] {
        let (input, mut storage) = plain_storage(&fields);
        if materialize {
            _ = storage.parts_mut();
        }

        for reserve in [0, 4096] {
            let mut output = RecordStorage::new();
            output.append_null_field();
            storage.resolved(&input).copy_into_storage(&mut output, reserve);
            assert_eq!(output.iter().collect::<Vec<_>>(), fields);
            assert_eq!(output.bytes(), owned.concat());
            assert!(output.iter().enumerate().all(|(i, _)| output.is_null(i) == Some(false)));
        }
    }
}

#[test]
fn packed_pushes_materialize_before_appending_input_scratch_or_null_fields() {
    for operation in 0..3 {
        let (input, mut storage) = plain_storage(&[b"", b"abc", b""]);
        storage.mark_input_nulls_empty();
        match operation {
            0 => assert!(storage.try_push_input_bounded(7..8, true, 4, 1)),
            1 => {
                storage.scratch_extend_from_slice(b"xyz");
                assert!(storage.try_push_scratch_bounded(0..3, true, 4, 3));
            }
            _ => storage.push_null(input.len()),
        }
        let last = match operation {
            0 => (b"a".as_slice(), false),
            1 => (b"xyz".as_slice(), false),
            _ => (b"".as_slice(), true),
        };
        check_resolved(storage.resolved(&input), &[(b"", true), (b"abc", false), (b"", true), last]);
        assert_eq!(storage.plain_ends, []);
        assert_eq!(storage.plain_nulls, 0);
    }
}

#[test]
fn span_reservation_and_shrinking_retain_live_ranges_and_unescape_scratch() {
    let (input, mut storage) = plain_storage(&[b"abc", b"tail"]);
    storage.scratch_extend_from_slice(b"scratch");
    storage.scratch_reserve(200);
    assert!(storage.scratch_capacity() >= 207);
    storage.reserve(100);
    assert!(storage.capacity() >= 100);
    storage.shrink_to(3);
    assert_eq!(storage.get(&input, 0), Some(b"abc".as_slice()));
    assert_eq!(storage.get(&input, 1), Some(b"tail".as_slice()));
    assert!(storage.capacity() >= 3);
    storage.shrink_scratch_to(9);
    assert_eq!(storage.scratch, b"scratch");
    assert!(storage.scratch_capacity() >= 9);
    assert!(!storage.begin(&input, input.len() - 1));
    assert_eq!(storage.len(), 2);
    assert_eq!(storage.scratch, b"scratch");
    assert!(storage.begin(&input, input.len()));
    assert_eq!(storage.len(), 0);
    assert_eq!(storage.scratch_len(), 0);
    assert_eq!(storage.plain_nulls, 0);
    assert_eq!(storage.input_len(), input.len());
    storage.clear();
    assert_eq!(storage.input_len(), 0);
}

#[test]
fn materializing_packed_nulls_preserves_their_exact_cursor_offsets() {
    let (input, mut storage) = plain_storage(&[b"", b"abc", b""]);
    storage.mark_input_nulls_empty();
    let before = storage.iter().collect::<Vec<_>>();
    assert_eq!(before[0].range(), 6..6);
    assert_eq!(before[2].range(), 11..11);
    _ = storage.spans_mut();
    assert_eq!(storage.iter().collect::<Vec<_>>(), before);
    check_resolved(storage.resolved(&input), &[(b"", true), (b"abc", false), (b"", true)]);
}

#[test]
fn clearing_null_marked_packed_records_resets_nulls_and_preserves_contract() {
    let (input, mut storage) = plain_storage(&[b"", b"abc"]);
    storage.mark_input_nulls_empty();
    storage.scratch_extend_from_slice(b"seed");

    storage.clear_spans();
    assert_eq!(storage.len(), 0);
    assert_eq!(storage.scratch_len(), 4);
    assert_eq!(storage.input_len(), input.len());
    assert!(storage.try_push_input_bounded(7..10, false, 4, 16));
    assert!(storage.try_push_scratch_bounded(0..4, false, 4, 16));
    check_resolved(storage.resolved(&input), &[(b"abc", false), (b"seed", false)]);

    let (_, mut storage) = plain_storage(&[b"", b"abc"]);
    storage.mark_input_nulls_empty();
    storage.scratch_extend_from_slice(b"seed");

    storage.clear();
    assert_eq!(storage.len(), 0);
    assert_eq!(storage.scratch_len(), 0);
    assert_eq!(storage.input_len(), 0);
    assert!(storage.begin(b"xyz", Span::MAX_OFFSET));
    assert!(storage.try_push_input_bounded(0..3, false, 4, 16));
    check_resolved(storage.resolved(b"xyz"), &[(b"xyz", false)]);
}

#[test]
fn packed_trimming_calls_the_policy_and_retains_each_trimmed_field() {
    let (input, mut storage) = plain_storage(&[b" a ", b"", b" tail "]);
    let mut quoted = Vec::new();
    storage.trim_ascii_where(&input, |is_quoted| {
        quoted.push(is_quoted);
        !is_quoted
    });
    assert_eq!(quoted, [false; 3]);
    check_resolved(storage.resolved(&input), &[(b"a", false), (b"", false), (b"tail", false)]);
}

#[test]
fn custom_null_marking_visits_packed_values_before_replacing_matching_fields() {
    let (input, mut storage) = plain_storage(&[b"NULL", b"tail"]);
    let mut visited = Vec::new();
    storage.mark_input_nulls(&input, |field| {
        visited.push(field.to_vec());
        field == b"NULL"
    });
    assert_eq!(visited, [b"NULL".to_vec(), b"tail".to_vec()]);
    check_resolved(storage.resolved(&input), &[(b"", true), (b"tail", false)]);
}

#[test]
fn mutable_parts_materialize_existing_fields_before_replacing_one_with_scratch() {
    let (input, mut storage) = plain_storage(&[b"first", b"last"]);
    {
        let (spans, scratch) = storage.parts_mut();
        assert_eq!(spans.len(), 2);
        scratch.extend_from_slice(b"edited");
        spans[1] = Span::from_valid_range(Source::Scratch, 0..6, true);
    }
    check_resolved(storage.resolved(&input), &[(b"first", false), (b"edited", false)]);
    assert_eq!(storage.resolved(&input).source(1), Some(Source::Scratch));
}

#[test]
fn null_scans_stop_at_the_first_marker_requiring_materialization() {
    let mut fields = vec![b"x".as_slice(); 140];
    fields[64] = b"";
    let (input, mut storage) = plain_storage(&fields);
    NULL_SCAN_FIELDS.set(0);
    storage.mark_input_nulls_empty();
    assert_eq!(NULL_SCAN_FIELDS.get(), 65);
    assert_eq!(storage.resolved(&input).is_null(64), Some(true));
    let (input, mut storage) = plain_storage(&[b"\\N", b"tail", b"other"]);
    NULL_SCAN_FIELDS.set(0);
    storage.mark_input_nulls_mysql(&input);
    assert_eq!(NULL_SCAN_FIELDS.get(), 1);
    check_resolved(storage.resolved(&input), &[(b"", true), (b"tail", false), (b"other", false)]);
}

#[test]
fn a_mysql_marker_prefix_does_not_materialize_or_mark_a_longer_field() {
    let (input, mut storage) = plain_storage(&[b"\\Ntail", b"other"]);
    let capacity = storage.spans.capacity();
    storage.mark_input_nulls_mysql(&input);
    assert_eq!(storage.spans.capacity(), capacity);
    assert_eq!(storage.plain_ends.len(), 3);
    check_resolved(storage.resolved(&input), &[(b"\\Ntail", false), (b"other", false)]);
}

#[test]
fn packed_source_lookup_accepts_every_actual_field_and_rejects_the_next_index() {
    let (input, storage) = plain_storage(&[b"first", b"last"]);
    let resolved = storage.resolved(&input);
    assert_eq!(resolved.source(0), Some(Source::Input));
    assert_eq!(resolved.source(1), Some(Source::Input));
    assert_eq!(resolved.source(2), None);
    let source = resolved.into_source();
    assert_eq!(
        source.slow_len, 0,
        "a packed endpoint table must not be tagged as containing Span entries"
    );
    assert_eq!(source.get(0), Some(b"first".as_slice()));
    assert_eq!(source.get(1), Some(b"last".as_slice()));
    assert_eq!(source.get(2), None);
}

#[test]
fn copying_no_fields_does_not_allocate_an_unused_endpoint_table() {
    let mut storage = SpanStorage::with_capacity(0);
    assert!(storage.begin(b"", 0));
    let mut output = RecordStorage::new();
    let capacity = output.field_capacity();
    storage.resolved(b"").copy_into_storage(&mut output, 0);
    assert_eq!(output.len(), 0);
    assert_eq!(output.field_capacity(), capacity);
}

#[test]
fn scratch_and_quoted_first_fields_keep_the_materialized_source_discriminator() {
    let input = b"abcdef";
    for scratch in [false, true] {
        let mut storage = SpanStorage::with_capacity(0);
        assert!(storage.begin(input, input.len()));
        if scratch {
            storage.scratch_extend_from_slice(b"edited");
            assert!(storage.try_push_scratch_bounded(0..6, true, 1, 6));
        } else {
            assert!(storage.try_push_input_bounded(0..6, true, 1, 6));
        }
        let source = storage.resolved(input).into_source();
        assert_eq!(
            source.fast_len, 0,
            "quoted or scratch spans cannot be decoded as packed plain endpoints"
        );
        assert_eq!(source.get(0), Some(if scratch { b"edited".as_slice() } else { input.as_slice() }));
        assert_eq!(source.get(1), None);
    }
}

#[test]
fn span_types_debug_prints_metadata_without_raw_bytes() {
    let (input, mut storage) = plain_storage(&[b"SECRET_SPAN_PAYLOAD", b"second"]);
    storage.scratch_extend_from_slice(b"SECRET_SCRATCH_XYZ");

    let storage_debug = alloc::format!("{storage:?}");
    assert!(storage_debug.contains("SpanStorage"));
    assert!(storage_debug.contains("len: 2"));
    assert!(storage_debug.contains("scratch_len: 18"));
    assert!(!storage_debug.contains("SECRET_SPAN_PAYLOAD"));
    assert!(!storage_debug.contains("SECRET_SCRATCH_XYZ"));
    assert!(!storage_debug.contains("83, 69, 67"));

    let plain_resolved = storage.resolved(&input);
    let plain_debug = alloc::format!("{plain_resolved:?}");
    assert!(plain_debug.contains("ResolvedSpans"));
    assert!(plain_debug.contains("len: 2"));
    assert!(plain_debug.contains("mode: \"plain\""));
    assert!(!plain_debug.contains("SECRET_SPAN_PAYLOAD"));
    assert!(!plain_debug.contains("SECRET_SCRATCH_XYZ"));
    assert!(!plain_debug.contains("83, 69, 67"));

    let mut plain_iter = plain_resolved.fields();
    assert_eq!(plain_iter.next(), Some(b"SECRET_SPAN_PAYLOAD".as_slice()));
    let iter_debug = alloc::format!("{plain_iter:?}");
    assert!(iter_debug.contains("ResolvedSpanIter"));
    assert!(iter_debug.contains("remaining: 1"));
    assert!(!iter_debug.contains("SECRET_SPAN_PAYLOAD"));
    assert!(!iter_debug.contains("SECRET_SCRATCH_XYZ"));
    assert!(!iter_debug.contains("83, 69, 67"));

    _ = storage.spans_mut();
    let spans_resolved = storage.resolved(&input);
    let spans_debug = alloc::format!("{spans_resolved:?}");
    assert!(spans_debug.contains("ResolvedSpans"));
    assert!(spans_debug.contains("mode: \"spans\""));
    assert!(!spans_debug.contains("SECRET_SPAN_PAYLOAD"));
    assert!(!spans_debug.contains("SECRET_SCRATCH_XYZ"));
    assert!(!spans_debug.contains("83, 69, 67"));
}

#[test]
fn span_set_mark_input_nulls_rebuilds_input_end_bound() {
    let input = b"abc,NULL";
    let mut set = SpanSet::new();
    set.push(Source::Input, 0..3, false);
    set.push(Source::Input, 4..8, false);
    assert_eq!(set.input_end(), 8);
    set.mark_input_nulls(input, |field| field == b"NULL");
    assert_eq!(set.input_end(), 4);
}
