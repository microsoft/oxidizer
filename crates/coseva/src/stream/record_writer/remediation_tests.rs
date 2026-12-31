// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use core::iter;
use core::num::NonZeroUsize;
use std::panic;

use bytesbuf::mem::GlobalPool;
use serde::Serializer;

use super::*;
#[cfg(any(test, feature = "serde"))]
use crate::config::WriteHeaders;
use crate::encoding::EncodeVisitor;
struct FailsAfterField;

impl CsvEncode for FailsAfterField {
    fn csv_encode<V: EncodeVisitor + ?Sized>(&self, visitor: &mut V) -> Result<(), Error> {
        visitor.visit_field(0, "name", b"partial")?;
        Err(Error::detailed(ErrorKind::Encode, "encoder stopped"))
    }

    fn field_names() -> &'static [&'static str] {
        &["name"]
    }
}

fn make_core(format: FormatOptions, count: FieldCount) -> RecordCore {
    RecordCore::build(Vec::new(), format, EmitOptions::new().field_count(count)).expect("valid encoder settings")
}

#[test]
fn ordinary_records_keep_the_csv_growth_reservation() {
    let mut core = make_core(FormatOptions::CSV, FieldCount::Flexible);
    core.emit_record(["a", "b"]).unwrap();
    assert_eq!(core.buffer(), b"a,b\n");
    assert_eq!(core.buffer.capacity(), 64);
}

#[test]
fn non_null_owned_records_use_whole_storage_appends_for_static_and_dynamic_csv() {
    fn check<F: CsvFormat>() {
        let mut core = RecordCore::<F>::build(Vec::new(), FormatOptions::CSV, EmitOptions::new()).unwrap();
        CSV_STORAGE_APPENDS.with(|count| count.set(0));
        core.emit_byte_record(&ByteRecord::from_iter(["a,b", "c"])).unwrap();
        assert_eq!(core.buffer(), b"\"a,b\",c\n");
        assert_eq!(CSV_STORAGE_APPENDS.with(Cell::get), 1);
        core.emit_text_record(&TextRecord::from_iter(["d", "e\"f"])).unwrap();
        assert_eq!(core.buffer(), b"\"a,b\",c\nd,\"e\"\"f\"\n");
        assert_eq!(CSV_STORAGE_APPENDS.with(Cell::get), 2);
    }
    check::<Csv>();
    check::<Dynamic>();
}

#[test]
fn pending_field_count_errors_rollback_the_entire_new_record() {
    let mut core = make_core(FormatOptions::CSV, FieldCount::Exact(2));
    core.emit_record(["kept", "row"]).unwrap();
    let start = core.begin_pending_record();
    let (mut count, mut empty) = (0, false);
    core.write_pending_field(&mut count, &mut empty, b"discarded").unwrap();
    let error = core.finish_pending_record(start, count, empty, None).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::FieldCountMismatch { expected: 2, actual: 1 });
    assert_eq!(core.buffer(), b"kept,row\n");
}

#[test]
fn pending_single_empty_fields_keep_their_width_and_quotes_after_committed_data() {
    for prefix in [false, true] {
        let mut core = make_core(FormatOptions::CSV, FieldCount::Exact(1));
        if prefix {
            core.emit_record(["kept"]).unwrap();
        }
        let start = core.begin_pending_record();
        let (mut count, mut empty) = (0, false);
        core.write_pending_field(&mut count, &mut empty, b"").unwrap();
        core.finish_pending_record(start, count, empty, None).unwrap();
        assert_eq!(core.buffer(), if prefix { b"kept\n\"\"\n".as_slice() } else { b"\"\"\n" });
    }
}

#[cfg(any(test, feature = "std"))]
#[test]
fn append_handoffs_do_not_emit_a_second_document_bom() {
    let memory = GlobalPool::new();
    let mut writer = RecordWriter::with_options(FormatOptions::CSV.write_bom(WriteBom::Emit), EmitOptions::new(), &memory).unwrap();
    writer.mark_started();
    assert!(writer.push(["appended"]).unwrap().next().is_none());
    assert_eq!(writer.finish().unwrap().unwrap().to_vec(), b"appended\n");
}

#[test]
fn storage_fast_paths_commit_the_first_bom_once_for_both_record_types() {
    for text_first in [false, true] {
        let mut core = make_core(FormatOptions::CSV.write_bom(WriteBom::Emit), FieldCount::Flexible);
        let bytes = ByteRecord::from_iter(["a", "b"]);
        let text = TextRecord::from_iter(["c", "d"]);
        if text_first {
            core.emit_text_record(&text).unwrap();
            assert!(core.started);
            assert_eq!(core.buffer(), b"\xef\xbb\xbfc,d\n");
            core.emit_byte_record(&bytes).unwrap();
            assert_eq!(core.buffer(), b"\xef\xbb\xbfc,d\na,b\n");
        } else {
            core.emit_byte_record(&bytes).unwrap();
            assert!(core.started);
            assert_eq!(core.buffer(), b"\xef\xbb\xbfa,b\n");
            core.emit_text_record(&text).unwrap();
            assert_eq!(core.buffer(), b"\xef\xbb\xbfa,b\nc,d\n");
        }
    }
}

#[cfg(any(test, feature = "serde"))]
#[test]
fn failed_display_serialization_retains_scratch_and_header_allocations_for_retry() {
    struct Formatted(bool);
    impl fmt::Display for Formatted {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("formatted value")?;
            if self.0 { Err(fmt::Error) } else { Ok(()) }
        }
    }
    impl Serialize for Formatted {
        fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            serializer.collect_str(self)
        }
    }
    #[derive(::serde::Serialize)]
    struct Row {
        value: Formatted,
    }

    for headers in [WriteHeaders::None, WriteHeaders::Auto] {
        let mut core = RecordCore::<Dynamic>::build(Vec::new(), FormatOptions::CSV, EmitOptions::new().headers(headers)).unwrap();
        let error = core.serialize(&Row { value: Formatted(true) }).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Serde);
        assert_eq!(core.buffer(), b"");
        let capacity = core.serde_scratch.capacity();
        let pointer = core.serde_scratch.as_ptr();
        assert!(capacity >= b"formatted value".len());
        if headers == WriteHeaders::Auto {
            assert_eq!(core.serde_header.iter().collect::<Vec<_>>(), [b"value"]);
        }
        for _ in 0..2 {
            core.serialize(&Row { value: Formatted(false) }).unwrap();
            assert_eq!(core.serde_scratch.capacity(), capacity);
            assert_eq!(core.serde_scratch.as_ptr(), pointer);
        }
        assert_eq!(
            core.buffer(),
            if headers == WriteHeaders::Auto {
                b"value\nformatted value\nformatted value\n".as_slice()
            } else {
                b"formatted value\nformatted value\n".as_slice()
            }
        );
    }
}

#[test]
fn failed_frames_preserve_committed_prefix_and_do_not_commit_bom_or_width() {
    let prefix = b"committed\n";
    for kind in 0..3 {
        let mut core = make_core(FormatOptions::CSV, FieldCount::MatchFirst);
        core.buffer.extend_from_slice(prefix);
        let error = match kind {
            0 => core.encode(&FailsAfterField).unwrap_err(),
            1 => {
                core.field_count = FieldCount::Exact(2);
                core.emit_record(["only-one"]).unwrap_err()
            }
            _ => {
                core.direct_format = DirectEncodeFormat::new(core.direct_format.dialect(), Quoting::Never, core.direct_format.nulls());
                core.emit_record(["first", "bad,field"]).unwrap_err()
            }
        };
        assert_eq!(core.buffer(), prefix);
        assert!(!core.started);
        assert_eq!(core.expected_fields, None);
        assert!(matches!(error.kind(), ErrorKind::Encode | ErrorKind::FieldCountMismatch { .. }));
    }

    let mut core = make_core(FormatOptions::CSV.write_bom(WriteBom::Emit), FieldCount::Exact(2));
    assert_eq!(
        core.emit_record(["bad"]).unwrap_err().kind(),
        ErrorKind::FieldCountMismatch { expected: 2, actual: 1 }
    );
    assert_eq!(core.buffer(), b"");
    assert!(!core.started);
    core.emit_record(["a", "b"]).unwrap();
    core.emit_record(["c", "d"]).unwrap();
    assert_eq!(core.buffer(), b"\xef\xbb\xbfa,b\nc,d\n");
    assert!(core.started);
}

#[test]
fn panicking_iterators_rollback_the_record_frame_without_losing_prefix() {
    let mut core = make_core(FormatOptions::CSV, FieldCount::Flexible);
    core.emit_record(["kept"]).unwrap();
    let iter = iter::once(b"partial".as_slice()).chain(iter::from_fn(|| -> Option<&[u8]> { panic!("injected encoder panic") }));
    let panic = panic::catch_unwind(panic::AssertUnwindSafe(|| core.emit_record(iter)));
    panic.unwrap_err();
    assert_eq!(core.buffer(), b"kept\n");
    core.emit_record(["after"]).unwrap();
    assert_eq!(core.into_vec(), b"kept\nafter\n");
}

#[test]
fn existing_records_seed_match_first_and_malformed_prefixes_propagate_errors() {
    let mut core = RecordCore::<Dynamic>::build(
        b"old,row\n".to_vec(),
        FormatOptions::CSV,
        EmitOptions::new().field_count(FieldCount::MatchFirst),
    )
    .unwrap();
    assert!(core.started);
    assert_eq!(core.expected_fields, Some(2));
    assert_eq!(
        core.emit_record(["one"]).unwrap_err().kind(),
        ErrorKind::FieldCountMismatch { expected: 2, actual: 1 }
    );
    assert_eq!(core.buffer(), b"old,row\n");
    core.emit_record(["new", "row"]).unwrap();
    assert_eq!(core.buffer(), b"old,row\nnew,row\n");

    for input in [b"bad\"quote\n".as_slice(), b"\"unterminated"] {
        let error = RecordCore::<Dynamic>::build(
            input.to_vec(),
            FormatOptions::CSV,
            EmitOptions::new().field_count(FieldCount::MatchFirst),
        )
        .unwrap_err();
        assert!(matches!(
            error.kind(),
            ErrorKind::UnexpectedQuote | ErrorKind::UnterminatedQuotedField
        ));
    }
    let error = RecordCore::<Dynamic>::build(
        b"\xef\xbb\xbfvalue\n".to_vec(),
        FormatOptions::CSV.read_bom(crate::config::ReadBom::Reject),
        EmitOptions::new().field_count(FieldCount::MatchFirst),
    )
    .unwrap_err();
    assert_eq!(error.kind(), ErrorKind::RejectedBom);
}

#[test]
fn static_slice_and_storage_paths_commit_once_and_validate_width_before_writing() {
    let mut core = RecordCore::<Csv>::build(Vec::new(), FormatOptions::CSV, EmitOptions::new().field_count(FieldCount::Exact(2))).unwrap();
    core.emit_slices(&[b"a", b"b"]).unwrap();
    assert!(core.started);
    assert!(core.emit_byte_record(&ByteRecord::from_iter(["bad"])).is_err());
    assert_eq!(core.buffer(), b"a,b\n");
    core.emit_text_record(&TextRecord::from_iter(["c,d", "e"])).unwrap();
    assert_eq!(core.buffer(), b"a,b\n\"c,d\",e\n");

    let mut core = make_core(FormatOptions::CSV.quote(b'\'').write_bom(WriteBom::Emit), FieldCount::Flexible);
    core.emit_text_record(&TextRecord::from_iter(["a,b"])).unwrap();
    core.emit_byte_record(&ByteRecord::from_iter(["c,d"])).unwrap();
    assert_eq!(core.buffer(), b"\xef\xbb\xbf'a,b'\n'c,d'\n");
}

#[test]
fn pending_records_resume_after_a_nonzero_prefix_and_rollback_deferred_errors() {
    let mut core = make_core(FormatOptions::CSV.nulls(Nulls::Mysql), FieldCount::Flexible);
    core.emit_record(["kept"]).unwrap();
    let start = core.begin_pending_record();
    assert_eq!(start, 5);
    let (mut count, mut empty) = (0, false);
    core.write_pending_field(&mut count, &mut empty, b"").unwrap();
    assert_eq!((count, empty), (1, true));
    core.write_pending_null(&mut count, &mut empty);
    assert_eq!(count, 2);
    core.finish_pending_record(start, count, empty, None).unwrap();
    assert_eq!(core.buffer(), b"kept\n,\\N\n");
    let start = core.begin_pending_record();
    core.buffer.extend_from_slice(b"discarded");
    let error = core
        .finish_pending_record(start, 1, false, Some(Error::detailed(ErrorKind::Encode, "deferred")))
        .unwrap_err();
    assert_eq!(error.to_string(), "deferred");
    assert_eq!(core.buffer(), b"kept\n,\\N\n");
}

#[test]
fn pending_guard_preserves_the_first_error_and_counts_later_fields_without_writing() {
    let memory = GlobalPool::new();
    let mut writer = RecordWriter::with_options(FormatOptions::CSV.quoting(Quoting::Never), EmitOptions::new(), &memory).unwrap();
    {
        let mut pending = writer.begin_record().unwrap();
        pending.write_field("bad,field").unwrap();
        let first = pending.deferred_error.as_ref().unwrap().to_string();
        let staged = pending.writer.as_ref().unwrap().core.buffer().to_vec();
        let count = pending.field_count;
        pending.write_field("later").unwrap();
        pending.write_null().unwrap();
        assert_eq!(pending.field_count, count + 2);
        assert_eq!(pending.writer.as_ref().unwrap().core.buffer(), staged);
        assert_eq!(pending.deferred_error.as_ref().unwrap().to_string(), first);
        assert!(format!("{pending:?}").contains(&format!("pending_fields: {}", count + 2)));
        assert_eq!(pending.finish().unwrap_err().to_string(), first);
    }
    assert_eq!(writer.core.buffer(), b"");
    assert!(writer.failure().is_none());
    assert!(writer.push(["valid"]).unwrap().next().is_none());
    assert_eq!(writer.finish().unwrap().unwrap().to_vec(), b"valid\n");
}

#[test]
fn dropping_pending_fields_is_transactional_and_empty_record_is_not_a_null() {
    let memory = GlobalPool::new();
    let mut writer = RecordWriter::<Csv>::new(EmitOptions::new(), &memory).unwrap();
    assert!(writer.push(["kept"]).unwrap().next().is_none());
    {
        let mut pending = writer.begin_record().unwrap();
        pending.write_field("discarded").unwrap();
        pending.write_null().unwrap();
    }
    assert_eq!(writer.core.buffer(), b"");
    assert!(writer.failure().is_none());
    assert!(writer.begin_record().unwrap().finish().unwrap().next().is_none());
    let mut pending = writer.begin_record().unwrap();
    pending.write_field("").unwrap();
    assert!(pending.finish().unwrap().next().is_none());
    assert_eq!(writer.finish().unwrap().unwrap().to_vec(), b"kept\n\n\"\"\n");
}

#[test]
fn finished_writers_reject_push_and_latch_the_diagnostic() {
    let memory = GlobalPool::new();
    let mut writer = RecordWriter::<Csv>::new(EmitOptions::new(), &memory).unwrap();
    assert!(writer.push(["tail"]).unwrap().next().is_none());
    assert_eq!(writer.finish_in_place().unwrap().unwrap().to_vec(), b"tail\n");
    assert!(writer.is_finished());
    assert!(writer.finish_in_place().unwrap().is_none());
    let error = writer.push(["late"]).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Configuration);
    assert_eq!(error.to_string(), "cannot push records after finish");
    assert!(writer.failure().is_none());
    assert!(writer.finish_in_place().unwrap().is_none());
    writer.cancel();
    assert_eq!(writer.failure().unwrap().kind(), ErrorKind::Cancelled);
    assert_eq!(writer.flush().unwrap_err().kind(), ErrorKind::Cancelled);
    assert_eq!(writer.begin_record().unwrap_err().kind(), ErrorKind::Cancelled);
    assert_eq!(writer.finish_in_place().unwrap_err().kind(), ErrorKind::Cancelled);
}

#[test]
fn chunk_drain_is_fused_and_forgotten_drains_cancel_push_and_finish() {
    let memory = GlobalPool::new();
    let options = EmitOptions::new().output_chunk_size(NonZeroUsize::new(2).unwrap());
    let mut writer = RecordWriter::<Csv>::new(options, &memory).unwrap();
    {
        let mut chunks = writer.push(["abc"]).unwrap();
        assert!(chunks.writer.active);
        assert_eq!(chunks.next().unwrap().to_vec(), b"ab");
        assert_eq!(chunks.next().unwrap().to_vec(), b"c\n");
        assert!(chunks.next().is_none());
        assert!(!chunks.writer.active);
        assert!(chunks.next().is_none());
    }
    assert!(!writer.active);
    for finish in [false, true] {
        let mut writer = RecordWriter::<Csv>::new(options, &memory).unwrap();
        mem::forget(writer.push(["abc"]).unwrap());
        let error = if finish {
            writer.finish_in_place().unwrap_err()
        } else {
            writer.push(["later"]).unwrap_err()
        };
        assert_eq!(error.kind(), ErrorKind::Cancelled);
    }
    let mut writer = RecordWriter::<Csv>::new(options, &memory).unwrap();
    drop(writer.push(["abc"]).unwrap());
    assert!(!writer.active);
    assert_eq!(writer.failure().unwrap().kind(), ErrorKind::Cancelled);
}

#[test]
fn core_clear_reclaims_outliers_but_keeps_live_document_state() {
    let mut core = make_core(FormatOptions::CSV, FieldCount::MatchFirst);
    core.emit_record(["a", "b"]).unwrap();
    core.buffer.reserve(256 * 1024);
    let buffer_before = core.buffer.capacity();
    #[cfg(any(test, feature = "serde"))]
    let (scratch_before, header_before) = {
        core.serde_scratch = Vec::with_capacity(256 * 1024);
        core.serde_header = ByteRecord::with_capacity(2, 256 * 1024);
        core.serde_header.push_field("name");
        (core.serde_scratch.capacity(), core.serde_header.byte_capacity())
    };
    core.clear();
    assert_eq!(core.buffer(), b"");
    assert!(core.buffer.capacity() <= buffer_before);
    #[cfg(any(test, feature = "serde"))]
    {
        assert!(core.serde_scratch.capacity() <= scratch_before);
        assert!(core.serde_header.byte_capacity() <= header_before);
        assert!(core.serde_header.byte_capacity() >= core.serde_header.bytes_len());
        assert_eq!(core.serde_header.get(0), Some(b"name".as_slice()));
    }
    assert!(core.started);
    assert_eq!(core.expected_fields, Some(2));
    core.emit_record(["c", "d"]).unwrap();
    assert_eq!(core.buffer(), b"c,d\n");
}

#[cfg(any(test, feature = "index"))]
#[test]
fn counted_encoding_rolls_back_width_errors_without_losing_newline_counts() {
    struct TwoFields;
    impl CsvEncode for TwoFields {
        fn csv_encode<V: EncodeVisitor + ?Sized>(&self, visitor: &mut V) -> Result<(), Error> {
            visitor.visit_field(0, "one", b"a\nb")?;
            visitor.visit_field(1, "two", b"c")
        }
        fn field_names() -> &'static [&'static str] {
            &["one", "two"]
        }
    }
    let mut core = make_core(FormatOptions::CSV, FieldCount::Exact(1));
    core.emit_record(["kept"]).unwrap();
    core.encode_counted(&TwoFields).unwrap_err();
    assert_eq!(core.buffer(), b"kept\n");
    core.field_count = FieldCount::Flexible;
    assert_eq!(core.encode_counted(&TwoFields).unwrap(), (2, 2));
    assert_eq!(core.buffer(), b"kept\n\"a\nb\",c\n");
}

#[cfg(any(test, feature = "serde"))]
#[test]
fn resumed_buffers_do_not_emit_serde_headers_again_and_scratch_is_reclaimed() {
    #[derive(serde::Serialize)]
    struct Row {
        name: &'static str,
    }
    let mut core = RecordCore::<Dynamic>::build(b"name\nold\n".to_vec(), FormatOptions::CSV, EmitOptions::new()).unwrap();
    core.serialize(&Row { name: "new" }).unwrap();
    assert_eq!(core.buffer(), b"name\nold\nnew\n");
    core.serde_scratch.reserve(256 * 1024);
    let before = core.serde_scratch.capacity();
    core.reclaim_scratch();
    assert!(core.serde_scratch.capacity() <= before);

    let memory = GlobalPool::new();
    let mut writer = RecordWriter::<Csv>::new(EmitOptions::new(), &memory).unwrap();
    assert!(writer.push(["tail"]).unwrap().next().is_none());
    writer.core.serde_scratch = Vec::with_capacity(256 * 1024);
    let before_flush = writer.core.serde_scratch.capacity();
    assert_eq!(writer.flush().unwrap().unwrap().to_vec(), b"tail\n");
    assert!(writer.core.serde_scratch.capacity() <= before_flush);
    writer.core.serde_scratch = Vec::with_capacity(256 * 1024);
    let before_finish = writer.core.serde_scratch.capacity();
    assert!(writer.finish_in_place().unwrap().is_none());
    assert!(writer.core.serde_scratch.capacity() <= before_finish);
}

#[test]
fn drain_boundaries_reclaim_oversized_staging_buffer_and_keep_normal_capacity() {
    let memory = GlobalPool::new();
    let oversized = vec![b'x'; 64 * 1024];

    // Oversized record followed by flush() reclaims staging capacity.
    let mut writer = RecordWriter::<Csv>::new(EmitOptions::new(), &memory).unwrap();
    let mut out = Vec::new();
    for chunk in writer.push([oversized.as_slice()]).unwrap() {
        out.extend_from_slice(&chunk.to_vec());
    }
    let grown = writer.core.buffer.capacity();
    assert!(grown >= oversized.len());
    assert!(crate::reclaim::should_reclaim(grown, 0));
    if let Some(chunk) = writer.flush().unwrap() {
        out.extend_from_slice(&chunk.to_vec());
    }
    assert_eq!(out.len(), oversized.len() + 1);
    assert!(writer.core.buffer.capacity() < grown);
    assert_eq!(writer.core.buffer.capacity(), 8 * 1024);

    // Oversized record followed by finish_in_place() also reclaims staging capacity.
    out.clear();
    for chunk in writer.push([oversized.as_slice()]).unwrap() {
        out.extend_from_slice(&chunk.to_vec());
    }
    let grown_again = writer.core.buffer.capacity();
    assert!(grown_again >= oversized.len());
    if let Some(chunk) = writer.finish_in_place().unwrap() {
        out.extend_from_slice(&chunk.to_vec());
    }
    assert_eq!(out.len(), oversized.len() + 1);
    assert!(writer.core.buffer.capacity() < grown_again);
    assert_eq!(writer.core.buffer.capacity(), 8 * 1024);

    // Normal-sized staging capacity is retained across drain boundaries.
    let mut normal = RecordWriter::<Csv>::new(EmitOptions::new(), &memory).unwrap();
    assert!(normal.push(["alpha", "beta"]).unwrap().next().is_none());
    let normal_cap = normal.core.buffer.capacity();
    let normal_ptr = normal.core.buffer.as_ptr();
    assert!(normal_cap > 0);
    assert_eq!(normal.flush().unwrap().unwrap().to_vec(), b"alpha,beta\n");
    assert_eq!(normal.core.buffer.capacity(), normal_cap);
    assert_eq!(normal.core.buffer.as_ptr(), normal_ptr);
    assert!(normal.finish_in_place().unwrap().is_none());
    assert_eq!(normal.core.buffer.capacity(), normal_cap);
}

#[test]
fn forgotten_pending_record_cancels_writer_and_clears_staged_bytes() {
    let memory = GlobalPool::new();
    for finish in [false, true] {
        let mut writer = RecordWriter::<Csv>::new(EmitOptions::new(), &memory).unwrap();
        let mut pending = writer.begin_record().unwrap();
        pending.write_field("abandoned").unwrap();
        mem::forget(pending);
        let error = if finish {
            writer.finish_in_place().unwrap_err()
        } else {
            writer.push(["after"]).unwrap_err()
        };
        assert_eq!(error.kind(), ErrorKind::Cancelled);
        assert!(writer.core.buffer().is_empty());
    }
}

#[test]
fn panicking_memory_provider_poisons_writer_and_clears_staging() {
    #[derive(Debug)]
    struct PanickingMemory;
    impl bytesbuf::mem::Memory for PanickingMemory {
        fn reserve(&self, _min_bytes: usize) -> bytesbuf::BytesBuf {
            panic!("memory provider failure");
        }
    }

    let memory = PanickingMemory;
    let mut writer = RecordWriter::<Csv>::new(EmitOptions::new(), &memory).unwrap();
    let result = panic::catch_unwind(panic::AssertUnwindSafe(|| {
        let _ = writer.push(["a", "b"]);
    }));
    assert!(result.is_err());
    assert!(writer.core.buffer().is_empty());
    assert_eq!(writer.failure().unwrap().kind(), ErrorKind::Cancelled);
    assert_eq!(writer.push(["c", "d"]).unwrap_err().kind(), ErrorKind::Cancelled);
}
