// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use core::num::NonZeroUsize;
use std::io::Cursor;

use bytesbuf::mem::GlobalPool;

use super::*;
use crate::config::Quoting;
use crate::encoding::EncodeVisitor;
use crate::format::Csv;

#[test]
fn pending_io_record_debug_reports_pending_field_count() {
    let memory = GlobalPool::new();
    let mut writer = IoWriter::<_, Csv>::new(Vec::new(), EmitOptions::new(), &memory).unwrap();
    let mut pending = writer.begin_record().unwrap();
    pending.write_field("alpha").unwrap();
    pending.write_null().unwrap();
    let debug = format!("{pending:?}");
    assert!(debug.contains("pending_fields: 2"), "unexpected debug output: {debug}");
    pending.finish().unwrap();
}

#[test]
fn append_location_sentinel_preserves_tail_io_errors_at_the_largest_supported_length() {
    struct TailFailure {
        len: u64,
    }
    impl Seek for TailFailure {
        fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
            match pos {
                SeekFrom::End(0) => Ok(self.len),
                SeekFrom::Start(offset) => Ok(offset),
                _ => Err(io::Error::other("unexpected append seek")),
            }
        }
    }
    impl Read for TailFailure {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if buf.is_empty() {
                Ok(0)
            } else {
                Err(io::Error::new(io::ErrorKind::PermissionDenied, "tail access denied"))
            }
        }
    }
    for len in [usize::MAX as u64 - 2, usize::MAX as u64 - 1, usize::MAX as u64] {
        let error = document_state_for(&mut TailFailure { len }, FormatOptions::CSV).unwrap_err();
        assert_eq!(error.location(), Location::UNKNOWN);
        if len == usize::MAX as u64 {
            assert_eq!(error.kind(), ErrorKind::LocationOverflow);
        } else {
            assert_eq!(error.kind(), ErrorKind::Io(io::ErrorKind::PermissionDenied));
            assert_eq!(error.into_io_error().unwrap().to_string(), "tail access denied");
        }
    }
}

#[test]
fn resumed_documents_disable_bom_in_the_effective_writer_state() {
    let memory = GlobalPool::new();
    for (input, expected_prefix) in [(b"".as_slice(), BOM), (BOM, BOM), (b"old\n".as_slice(), b"old\n".as_slice())] {
        let (mut writer, resuming) = IoWriter::<_, Dynamic>::append_resuming(
            Cursor::new(input.to_vec()),
            FormatOptions::CSV.write_bom(WriteBom::Emit),
            EmitOptions::new(),
            &memory,
        )
        .unwrap();
        assert_eq!(resuming, input == b"old\n");
        writer.push(["new"]).unwrap();
        writer.finish().unwrap();
        let mut expected = expected_prefix.to_vec();
        expected.extend_from_slice(b"new\n");
        assert_eq!(writer.into_inner().unwrap().into_inner(), expected);
    }
}

#[test]
fn empty_pending_chunks_preserve_the_existing_borrowed_slice() {
    let memory = GlobalPool::new();
    for spare in [0, 4096] {
        let mut source = BytesBuf::new();
        source.reserve(4, &memory);
        source.put_slice(b"kept".as_slice());
        let mut pending = source.consume(4);
        let before = pending.first_slice().as_ptr();
        let mut scratch = BytesBuf::new();
        if spare != 0 {
            scratch.reserve(spare, &memory);
        }
        let spare_before = scratch.remaining_capacity();
        PENDING_VIEW_REPACKS.with(|count| count.set(0));
        enqueue_pending(&mut pending, &mut scratch, BytesView::new());
        assert_eq!(pending.to_vec(), b"kept");
        assert_eq!(pending.first_slice().as_ptr(), before);
        assert!(scratch.is_empty());
        assert_eq!(scratch.remaining_capacity(), spare_before);
        assert_eq!(PENDING_VIEW_REPACKS.with(Cell::get), 0);
    }
}

#[test]
fn append_scans_budget_small_documents_and_cap_large_document_buffers() {
    for (len, capacity) in [
        (1, 256),
        (191, 256),
        (192, 256),
        (193, 257),
        (256, 320),
        (4096, 4160),
        (65471, 65535),
        (65472, 65536),
        (65473, 65536),
        (65536, 65536),
        (1 << 20, 65536),
    ] {
        assert_eq!(
            append_scan_options(len),
            ParseOptions::new().headers(Headers::None).buffer_capacity(capacity),
            "document bytes={len}"
        );
    }
}

#[test]
fn enqueueing_the_first_pending_chunk_moves_it_without_repacking_spare_capacity() {
    let memory = GlobalPool::new();
    for spare in [0, 4096] {
        let mut source = BytesBuf::new();
        source.reserve(4, &memory);
        source.put_slice(b"kept".as_slice());
        let chunk = source.consume(4);
        let pointer = chunk.first_slice().as_ptr();
        let mut pending = BytesView::new();
        let mut scratch = BytesBuf::new();
        if spare != 0 {
            scratch.reserve(spare, &memory);
        }
        let capacity = scratch.remaining_capacity();
        PENDING_VIEW_REPACKS.set(0);
        enqueue_pending(&mut pending, &mut scratch, chunk);
        assert_eq!(pending.to_vec(), b"kept");
        assert_eq!(pending.first_slice().as_ptr(), pointer);
        assert_eq!(scratch.remaining_capacity(), capacity);
        assert_eq!(PENDING_VIEW_REPACKS.get(), 0);
    }
}

#[test]
fn append_scanning_allocates_the_exact_bounded_window_for_the_real_document_length() {
    for (length, capacity) in [(192, 256), (193, 257), (194, 258)] {
        let mut input = vec![b'x'; length];
        input[length - 1] = b'\n';
        let state = document_state_for(&mut Cursor::new(input), FormatOptions::CSV).unwrap();
        assert_eq!(state, DocumentState::Started(Some(1)));
        assert_eq!(APPEND_SCAN_CAPACITY.get(), capacity);
    }
}

#[test]
fn append_probes_remain_visible_when_nul_is_a_quote_or_comment_marker() {
    for format in [FormatOptions::CSV.quote(0), FormatOptions::CSV.comment(Some(0))] {
        format.validate().unwrap();
        assert_eq!(
            document_state_for(&mut Cursor::new(b"old\n"), format).unwrap(),
            DocumentState::Started(Some(1)),
        );
    }
}

#[test]
fn append_propagates_the_final_seek_error_after_successfully_inspecting_the_document() {
    #[derive(Debug)]
    struct FailFinalSeek {
        input: Cursor<Vec<u8>>,
        end_seeks: usize,
    }
    impl Read for FailFinalSeek {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.input.read(buf)
        }
    }
    impl Write for FailFinalSeek {
        fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
            panic!("append initialization must not write bytes")
        }
        fn flush(&mut self) -> io::Result<()> {
            panic!("append initialization must not flush the destination")
        }
    }
    impl Seek for FailFinalSeek {
        fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
            if pos == SeekFrom::End(0) {
                self.end_seeks += 1;
                if self.end_seeks == 2 {
                    return Err(io::Error::new(io::ErrorKind::PermissionDenied, "final append seek failed"));
                }
            }
            self.input.seek(pos)
        }
    }

    let memory = GlobalPool::new();
    for input in [b"".as_slice(), b"a\n"] {
        let error = IoWriter::append(
            FailFinalSeek {
                input: Cursor::new(input.to_vec()),
                end_seeks: 0,
            },
            FormatOptions::CSV,
            EmitOptions::new(),
            &memory,
        )
        .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Io(io::ErrorKind::PermissionDenied));
        assert_eq!(error.location(), Location::UNKNOWN);
        assert_eq!(error.into_io_error().unwrap().to_string(), "final append seek failed");
    }
}

#[derive(Debug, Default)]
struct Sink {
    bytes: Vec<u8>,
    writes: usize,
    flushes: usize,
    write_mode: WriteMode,
    flush_mode: FlushMode,
}

#[derive(Clone, Copy, Debug, Default)]
enum WriteMode {
    #[default]
    Normal,
    InterruptOnce,
    Fail,
    Zero,
}

#[derive(Clone, Copy, Debug, Default)]
enum FlushMode {
    #[default]
    Normal,
    InterruptOnce,
    Fail,
}

impl Write for Sink {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.writes += 1;
        match self.write_mode {
            WriteMode::InterruptOnce => {
                self.write_mode = WriteMode::Normal;
                return Err(io::ErrorKind::Interrupted.into());
            }
            WriteMode::Fail => return Err(io::Error::other("destination stopped")),
            WriteMode::Zero => return Ok(0),
            WriteMode::Normal => {}
        }
        let size = buf.len().min(2);
        self.bytes.extend_from_slice(&buf[..size]);
        Ok(size)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.flushes += 1;
        match self.flush_mode {
            FlushMode::InterruptOnce => {
                self.flush_mode = FlushMode::Normal;
                Err(io::ErrorKind::Interrupted.into())
            }
            FlushMode::Fail => Err(io::Error::other("flush stopped")),
            FlushMode::Normal => Ok(()),
        }
    }
}

struct Row;
impl CsvEncode for Row {
    fn csv_encode<V: EncodeVisitor + ?Sized>(&self, visitor: &mut V) -> Result<(), Error> {
        visitor.visit_field(0, "name", b"value")
    }
    fn field_names() -> &'static [&'static str] {
        &["name"]
    }
}

#[test]
fn all_writer_surfaces_propagate_encoding_errors_and_preserve_committed_bytes() {
    let memory = GlobalPool::new();
    for surface in 0..8 {
        let mut writer = IoWriter::<_, Csv>::new(Vec::new(), EmitOptions::new().field_count(FieldCount::Exact(2)), &memory).unwrap();
        writer.push(["kept", "row"]).unwrap();
        let error = match surface {
            0 => writer.push(["one"]).unwrap_err(),
            1 => writer.push_slices(&[b"one"]).unwrap_err(),
            2 => writer.push_nullable([Some("one")]).unwrap_err(),
            3 => writer.push_byte_record(&ByteRecord::from_iter(["one"])).unwrap_err(),
            4 => writer.push_text_record(&TextRecord::from_iter(["one"])).unwrap_err(),
            5 => writer.push_header::<Row>().unwrap_err(),
            6 => writer.push_encoded(&Row).unwrap_err(),
            _ => writer.push_encoded_many([Row]).unwrap_err(),
        };
        assert_eq!(error.error().kind(), ErrorKind::FieldCountMismatch { expected: 2, actual: 1 });
        assert!(!error.record_accepted());
        assert!(!error.is_io());
        writer.finish().unwrap();
        assert_eq!(writer.into_inner().unwrap(), b"kept,row\n");
    }
    let mut writer = IoWriter::<_, Csv>::new(Vec::new(), EmitOptions::new(), &memory).unwrap();
    writer.push_slices(&[b"a,b", b"c"]).unwrap();
    writer.finish().unwrap();
    assert_eq!(writer.into_inner().unwrap(), b"\"a,b\",c\n");
}

#[test]
fn write_zero_preserves_pending_bytes_and_retry_writes_only_the_suffix() {
    let memory = GlobalPool::new();
    let mut writer = IoWriter::<_, Csv>::new(
        Sink {
            write_mode: WriteMode::Zero,
            ..Sink::default()
        },
        EmitOptions::new().output_chunk_size(NonZeroUsize::new(2).unwrap()),
        &memory,
    )
    .unwrap();
    let error = writer.push(["abc"]).unwrap_err();
    assert!(error.record_accepted());
    assert!(error.is_io());
    assert_eq!(error.error().kind(), ErrorKind::Io(io::ErrorKind::WriteZero));
    assert_eq!(
        error.into_error().into_io_error().unwrap().to_string(),
        "failed to write CSV bytes to destination"
    );
    assert_eq!(writer.pending().to_vec(), b"abc\n");
    assert!(writer.failure().is_none());
    writer.output.write_mode = WriteMode::InterruptOnce;
    writer.output.flush_mode = FlushMode::InterruptOnce;
    writer.finish().unwrap();
    assert_eq!(writer.output.bytes, b"abc\n");
    assert!(writer.pending().is_empty());
    assert_eq!(writer.output.flushes, 2);
    let write_calls_before_finish = writer.output.writes;
    writer.finish().unwrap();
    assert_eq!(writer.output.writes, write_calls_before_finish);
}

#[test]
fn rejected_pending_record_is_rolled_back_and_failed_flush_is_retryable() {
    let memory = GlobalPool::new();
    let mut writer = IoWriter::with_options(
        Sink::default(),
        FormatOptions::CSV.quoting(Quoting::Never),
        EmitOptions::new(),
        &memory,
    )
    .unwrap();
    {
        let mut pending = writer.begin_record().unwrap();
        pending.write_field("bad,field").unwrap();
        pending.write_null().unwrap();
        assert_eq!(pending.finish().unwrap_err().error().kind(), ErrorKind::Encode);
    }
    writer.push(["kept"]).unwrap();
    writer.output.flush_mode = FlushMode::Fail;
    assert_eq!(writer.finish().unwrap_err().kind(), ErrorKind::Io(io::ErrorKind::Other));
    assert!(!writer.completed);
    assert_eq!(writer.output.bytes, b"kept\n");
    assert!(writer.pending().is_empty());
    writer.output.flush_mode = FlushMode::Normal;
    writer.finish().unwrap();
    assert_eq!(writer.output.bytes, b"kept\n");
}

#[test]
fn pending_bytes_must_drain_before_a_new_guard_or_record_is_started() {
    let memory = GlobalPool::new();
    let mut writer = IoWriter::<_, Csv>::new(
        Sink {
            write_mode: WriteMode::Fail,
            ..Sink::default()
        },
        EmitOptions::new().output_chunk_size(NonZeroUsize::new(2).unwrap()),
        &memory,
    )
    .unwrap();
    let first_err = writer.push(["old"]).unwrap_err();
    assert!(matches!(first_err, IoPushError::AfterAccept(_)));
    assert!(first_err.record_accepted());
    assert!(first_err.is_io());
    assert_eq!(first_err.error().kind(), ErrorKind::Io(io::ErrorKind::Other));
    assert!(first_err.to_string().contains("after accepting record"));
    assert!(core::error::Error::source(&first_err).is_some());

    // A subsequent push while earlier pending bytes fail to drain reports
    // BeforeAccept so the caller knows to flush and then retry pushing "retry".
    let second_err = writer.push(["retry"]).unwrap_err();
    assert!(matches!(second_err, IoPushError::BeforeAccept(_)));
    assert!(!second_err.record_accepted());
    assert!(second_err.is_io());
    assert_eq!(second_err.error().kind(), ErrorKind::Io(io::ErrorKind::Other));
    assert!(second_err.to_string().contains("before accepting record"));
    assert!(core::error::Error::source(&second_err).is_some());
    let converted: Error = second_err.into();
    assert_eq!(converted.kind(), ErrorKind::Io(io::ErrorKind::Other));

    assert_eq!(writer.begin_record().unwrap_err().kind(), ErrorKind::Io(io::ErrorKind::Other));
    assert_eq!(writer.pending().to_vec(), b"old\n");

    // Recover: drain earlier pending bytes, retry the rejected push, and add a new record.
    writer.output.write_mode = WriteMode::Normal;
    writer.flush().unwrap();
    writer.push(["retry"]).unwrap();
    let mut pending = writer.begin_record().unwrap();
    pending.write_field("new").unwrap();
    pending.finish().unwrap();
    writer.finish().unwrap();
    assert_eq!(writer.output.bytes, b"old\nretry\nnew\n");
}

#[test]
fn permanent_cancellation_and_push_after_finish_propagate_without_panics() {
    let memory = GlobalPool::new();
    for surface in 0..5 {
        let mut writer = IoWriter::<_, Csv>::new(Vec::new(), EmitOptions::new(), &memory).unwrap();
        mem::forget(writer.writer.push(["abandoned"]).unwrap());
        let error = match surface {
            0 => writer.begin_record().unwrap_err(),
            1 => writer.writer.flush().unwrap_err(),
            2 => writer.finish().unwrap_err(),
            3 => writer.flush().unwrap_err(),
            _ => writer.push(["later"]).unwrap_err().into_error(),
        };
        assert_eq!(error.kind(), ErrorKind::Cancelled);
    }
    let mut writer = IoWriter::<_, Csv>::new(Vec::new(), EmitOptions::new(), &memory).unwrap();
    writer.finish().unwrap();
    assert_eq!(writer.push(["late"]).unwrap_err().error().kind(), ErrorKind::Configuration);
    assert!(writer.failure().is_none());
    writer.finish().unwrap();
    assert_eq!(writer.get_ref(), b"");
}

#[test]
fn already_latched_cancellation_propagates_through_adapter_guards() {
    let memory = GlobalPool::new();
    for surface in 0..4 {
        let mut writer = IoWriter::<_, Csv>::new(Vec::new(), EmitOptions::new(), &memory).unwrap();
        mem::forget(writer.writer.push(["abandoned"]).unwrap());
        assert_eq!(writer.writer.flush().unwrap_err().kind(), ErrorKind::Cancelled);
        let error = match surface {
            0 => writer.begin_record().unwrap_err(),
            1 => writer.finish().unwrap_err(),
            2 => writer.flush().unwrap_err(),
            _ => writer.push(["later"]).unwrap_err().into_error(),
        };
        assert_eq!(error.kind(), ErrorKind::Cancelled);
    }
}

#[test]
fn pending_concatenation_preserves_order_and_ignores_empty_chunks() {
    let memory = GlobalPool::new();
    let mut pending = BytesView::new();
    let mut buf = BytesBuf::new();
    PENDING_VIEW_REPACKS.with(|count| count.set(0));
    for bytes in [b"ab".as_slice(), b"", b"cd", b"ef"] {
        let mut source = BytesBuf::new();
        source.reserve(bytes.len().max(1), &memory);
        source.put_slice(bytes);
        let len = source.len();
        enqueue_pending(&mut pending, &mut buf, source.consume(len));
    }
    assert_eq!(pending.to_vec(), b"abcdef");
    assert_eq!(PENDING_VIEW_REPACKS.with(Cell::get), 2);
    assert!(buf.is_empty());
    let mut sink = Sink::default();
    write_pending(&mut sink, &mut pending).unwrap();
    assert_eq!(sink.bytes, b"abcdef");
    assert_eq!(sink.writes, 3);
}

#[test]
fn append_resumes_bom_and_width_state_without_duplicating_headers() {
    let memory = GlobalPool::new();
    for input in [BOM, b"\xef\xbb\xbfold,row\n".as_slice()] {
        let mut writer = IoWriter::<_, Dynamic>::append(
            Cursor::new(input.to_vec()),
            FormatOptions::CSV.write_bom(WriteBom::Emit),
            EmitOptions::new().field_count(FieldCount::MatchFirst),
            &memory,
        )
        .unwrap();
        if input.len() > BOM.len() {
            assert_eq!(
                writer.push(["wrong-width"]).unwrap_err().error().kind(),
                ErrorKind::FieldCountMismatch { expected: 2, actual: 1 }
            );
        }
        writer.push(["new", "row"]).unwrap();
        writer.finish().unwrap();
        let mut expected = input.to_vec();
        expected.extend_from_slice(b"new,row\n");
        assert_eq!(writer.into_inner().unwrap().into_inner(), expected);
    }
}

#[test]
fn append_probe_uses_a_nonstructural_field_start_for_custom_dialects() {
    for dialect in [
        Dialect {
            delimiter: b'a',
            ..Dialect::CSV
        },
        Dialect {
            quote: b'a',
            ..Dialect::CSV
        },
        Dialect {
            record_ending: RecordEnding::Byte(b'a'),
            ..Dialect::CSV
        },
        Dialect {
            escape: Escape::Backslash(b'a'),
            ..Dialect::CSV
        },
        Dialect {
            escape: Escape::Unquoted(b'a'),
            ..Dialect::CSV
        },
        Dialect {
            comment: Some(b'a'),
            ..Dialect::CSV
        },
        Dialect {
            quote: b'b',
            ..Dialect::CSV
        },
        Dialect {
            delimiter: b'a',
            quote: b'x',
            record_ending: RecordEnding::Byte(b'z'),
            escape: Escape::Backslash(b'y'),
            comment: Some(b'b'),
            ..Dialect::CSV
        },
    ] {
        let byte = field_start_byte(dialect);
        assert!(byte.is_ascii_lowercase());
        let escape = match dialect.escape {
            Escape::Backslash(byte) | Escape::Unquoted(byte) => Some(byte),
            Escape::Mysql => Some(b'\\'),
            Escape::DoubleQuote => None,
        };
        assert!(
            ![
                Some(dialect.delimiter),
                Some(dialect.quote),
                Some(dialect.record_ending.byte()),
                dialect.comment,
                escape,
            ]
            .contains(&Some(byte))
        );
    }
}

#[test]
fn invalid_configuration_is_returned_before_allocation() {
    let memory = GlobalPool::new();
    let options = EmitOptions::new().output_chunk_size(NonZeroUsize::new(isize::MAX as usize + 1).unwrap());
    assert_eq!(
        IoWriter::<_, Csv>::new_append(Cursor::new(Vec::new()), options, &memory)
            .unwrap_err()
            .kind(),
        ErrorKind::Configuration,
    );
    let invalid = FormatOptions::CSV.delimiter(b'"');
    assert_eq!(
        IoWriter::<_, Dynamic>::append(Cursor::new(Vec::new()), invalid, EmitOptions::new(), &memory)
            .unwrap_err()
            .kind(),
        ErrorKind::Configuration,
    );
    let missing = "crates/coseva/src/stream/__missing__/output.csv";
    assert_eq!(
        IoWriter::<File, Dynamic>::create_path(missing, invalid, EmitOptions::new(), &memory)
            .unwrap_err()
            .kind(),
        ErrorKind::Configuration,
    );
    assert_eq!(
        open_append_path(missing, invalid, EmitOptions::new()).unwrap_err().kind(),
        ErrorKind::Configuration
    );
}

#[test]
fn multichunk_record_push_and_builder_repack_pending_view_once() {
    let memory = GlobalPool::new();
    let options = EmitOptions::new().output_chunk_size(NonZeroUsize::new(4).unwrap());
    let payload = b"abcdefghijklmnopqrstuvwxyz012345";

    // Push path: 33 bytes across 8 four-byte chunks repacks pending_view once.
    let mut writer = IoWriter::<_, Csv>::new(Vec::new(), options, &memory).unwrap();
    PENDING_VIEW_REPACKS.with(|count| count.set(0));
    writer.push([payload.as_slice()]).unwrap();
    assert_eq!(PENDING_VIEW_REPACKS.with(Cell::get), 1);
    writer.finish().unwrap();
    let mut expected = payload.to_vec();
    expected.push(b'\n');
    assert_eq!(writer.into_inner().unwrap(), expected);

    // Builder path: same multi-chunk record repacks pending_view once.
    let mut writer = IoWriter::<_, Csv>::new(Vec::new(), options, &memory).unwrap();
    PENDING_VIEW_REPACKS.with(|count| count.set(0));
    let mut pending = writer.begin_record().unwrap();
    pending.write_field(payload.as_slice()).unwrap();
    pending.finish().unwrap();
    assert_eq!(PENDING_VIEW_REPACKS.with(Cell::get), 1);
    writer.finish().unwrap();
    assert_eq!(writer.into_inner().unwrap(), expected);

    // Direct helper checks: empty iterator, empty chunks, single chunk, multi-chunk, and error propagation.
    let make_chunk = |bytes: &[u8]| {
        let mut source = BytesBuf::new();
        source.reserve(bytes.len().max(1), &memory);
        source.put_slice(bytes);
        let len = source.len();
        source.consume(len)
    };
    let mut pending = BytesView::new();
    let mut buf = BytesBuf::new();
    PENDING_VIEW_REPACKS.with(|count| count.set(0));
    enqueue_pending_chunks(&mut pending, &mut buf, core::iter::empty());
    assert!(pending.is_empty());
    assert_eq!(PENDING_VIEW_REPACKS.with(Cell::get), 0);

    enqueue_pending_chunks(&mut pending, &mut buf, [make_chunk(b""), make_chunk(b"ab")]);
    assert_eq!(pending.to_vec(), b"ab");
    assert_eq!(PENDING_VIEW_REPACKS.with(Cell::get), 0);

    enqueue_pending_chunks(&mut pending, &mut buf, [make_chunk(b""), make_chunk(b"cd"), make_chunk(b"ef")]);
    assert_eq!(pending.to_vec(), b"abcdef");
    assert_eq!(PENDING_VIEW_REPACKS.with(Cell::get), 1);
    assert!(buf.is_empty());
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn missing_path_errors_are_returned() {
    let memory = GlobalPool::new();
    let dir = tempfile::TempDir::new().unwrap();
    let missing = dir.path().join("__missing__").join("output.csv");
    assert_eq!(
        IoWriter::<File, Csv>::new_path(&missing, EmitOptions::new(), &memory)
            .unwrap_err()
            .kind(),
        ErrorKind::Io(io::ErrorKind::NotFound)
    );
    assert_eq!(
        IoWriter::<File, Csv>::new_append_path(&missing, EmitOptions::new(), &memory)
            .unwrap_err()
            .kind(),
        ErrorKind::Io(io::ErrorKind::NotFound)
    );
    assert_eq!(
        IoWriter::<File, Dynamic>::append_path(&missing, FormatOptions::CSV, EmitOptions::new(), &memory)
            .unwrap_err()
            .kind(),
        ErrorKind::Io(io::ErrorKind::NotFound)
    );
}

#[cfg(any(test, feature = "serde"))]
#[test]
fn append_with_headers_disabled_does_not_invent_a_serde_header() {
    #[derive(serde::Serialize)]
    struct Named {
        name: &'static str,
    }
    let memory = GlobalPool::new();
    let mut writer = IoWriter::<_, Dynamic>::append(
        Cursor::new(Vec::new()),
        FormatOptions::CSV,
        EmitOptions::new().headers(WriteHeaders::None),
        &memory,
    )
    .unwrap();
    writer.push_serialized(&Named { name: "value" }).unwrap();
    writer.finish().unwrap();
    assert_eq!(writer.into_inner().unwrap().into_inner(), b"value\n");
}
