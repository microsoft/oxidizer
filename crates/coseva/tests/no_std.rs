// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Behavioral coverage for the alloc-only crate surface.

#![cfg(not(feature = "std"))]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use bytesbuf::mem::testing::TransparentMemory;
use coseva::config::{EmitOptions, FormatOptions, Headers, ParseOptions};
use coseva::format::Csv;
use coseva::stream::adapters::{BytesWriter, SliceReader};
use coseva::stream::{ByteReader, RecordWriter};
use coseva::{ByteRecord, ErrorKind, FieldProjection, Predicate, TextRecord};

const OUTLIER_BYTES: usize = 512 * 1024;
#[derive(Clone, Copy, Default)]
struct Capture {
    enabled: bool,
    pointer: usize,
    released: bool,
}

thread_local! {
    static CAPTURE: Cell<Capture> = const { Cell::new(Capture {
        enabled: false, pointer: 0, released: false,
    }) };
}

struct CaptureGuard;

#[expect(
    clippy::unused_self,
    reason = "state access requires a live guard that resets capture during unwinding"
)]
impl CaptureGuard {
    fn new() -> Self {
        CAPTURE.with(|state| {
            assert_eq!(state.get().pointer, 0, "capture must not nest");
            state.set(Capture {
                enabled: true,
                ..Capture::default()
            });
        });
        Self
    }

    fn state(&self) -> Capture {
        CAPTURE.with(Cell::get)
    }
}

impl Drop for CaptureGuard {
    fn drop(&mut self) {
        CAPTURE.with(|state| state.set(Capture::default()));
    }
}

struct TrackingAllocator;

// SAFETY: Every allocation operation is forwarded unchanged to `System`.
unsafe impl GlobalAlloc for TrackingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: The caller upholds `GlobalAlloc::alloc`'s layout contract.
        let ptr = unsafe { System.alloc(layout) };
        let _ = CAPTURE.try_with(|state| {
            let capture = state.get();
            if capture.enabled && capture.pointer == 0 && layout.size() >= OUTLIER_BYTES && !ptr.is_null() {
                state.set(Capture {
                    pointer: ptr as usize,
                    ..capture
                });
            }
        });
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        let _ = CAPTURE.try_with(|state| {
            let capture = state.get();
            if ptr as usize == capture.pointer {
                state.set(Capture {
                    pointer: 0,
                    released: true,
                    ..capture
                });
            }
        });
        // SAFETY: The caller passes the pointer and layout returned by this allocator.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: The caller upholds `GlobalAlloc::realloc`'s pointer and layout contract.
        let replacement = unsafe { System.realloc(ptr, layout, new_size) };
        let _ = CAPTURE.try_with(|state| {
            let capture = state.get();
            if !replacement.is_null() {
                if ptr as usize == capture.pointer {
                    state.set(Capture {
                        pointer: replacement as usize,
                        released: capture.released || new_size < OUTLIER_BYTES,
                        ..capture
                    });
                } else if capture.enabled && capture.pointer == 0 && new_size >= OUTLIER_BYTES {
                    state.set(Capture {
                        pointer: replacement as usize,
                        ..capture
                    });
                }
            }
        });
        replacement
    }
}

#[global_allocator]
static ALLOCATOR: TrackingAllocator = TrackingAllocator;

#[cfg(feature = "compact_str")]
#[test]
fn alloc_only_compact_strings_decode_and_encode() {
    use compact_str::CompactString;
    use coseva::encoding::{CollectVisitor, DecodeField, EncodeField};

    let text = CompactString::decode_field(Some(b"short"), 0, "value").unwrap();
    assert_eq!(text, "short");
    let mut visitor = CollectVisitor::new();
    text.encode_to(0, "value", &mut visitor).unwrap();
    assert_eq!(visitor.fields(), &[b"short".to_vec()]);
}

#[cfg(feature = "multibyte")]
#[test]
fn alloc_only_multibyte_separators_round_trip() {
    let memory = TransparentMemory::new();
    let format = FormatOptions::CSV.delimiter_sequence(b"||").record_ending_sequence(b"<E>");
    let mut writer = BytesWriter::with_options(format, EmitOptions::new(), &memory).unwrap();
    writer.push(["a||b", "c<E>d"]).unwrap();
    let encoded = writer.finish_vec().unwrap();
    assert_eq!(encoded, b"\"a||b\"||\"c<E>d\"<E>");
    let mut parser = SliceReader::with_options(&encoded, format, ParseOptions::new().headers(Headers::None)).unwrap();
    let mut line = parser.next_line().unwrap().unwrap();
    assert_eq!(line.record().unwrap().iter().collect::<Vec<_>>(), [b"a||b".as_slice(), b"c<E>d"]);
}

#[test]
fn alloc_only_slice_reader_preserves_dialect_metadata() {
    let mut reader = SliceReader::with_options(
        b",\"\",value\n",
        FormatOptions::POSTGRES_COPY_CSV,
        ParseOptions::new().headers(Headers::None),
    )
    .expect("valid alloc-only reader");
    let mut line = reader.next_line().expect("valid CSV").expect("one record");
    let record = line.record().expect("valid CSV");

    assert_eq!(record.get(0), Some(&b""[..]));
    assert_eq!(record.get(1), Some(&b""[..]));
    assert_eq!(record.get(2), Some(&b"value"[..]));
    assert_eq!(record.is_null(0), Some(true));
    assert_eq!(record.is_null(1), Some(false));
}

#[test]
fn allocation_capture_is_thread_scoped_and_resets_after_unwind() {
    let guard = CaptureGuard::new();
    std::thread::spawn(|| {
        let bytes = vec![1u8; OUTLIER_BYTES];
        std::hint::black_box(bytes);
    })
    .join()
    .unwrap();
    assert_eq!(guard.state().pointer, 0);
    assert!(!guard.state().released);
    drop(guard);
    let result = std::panic::catch_unwind(|| {
        let _guard = CaptureGuard::new();
        panic!("injected capture unwind");
    });
    assert!(result.is_err());
    let guard = CaptureGuard::new();
    assert_eq!(guard.state().pointer, 0);
    assert!(!guard.state().released);
}

#[test]
fn alloc_only_bytes_writer_reports_policy_errors() {
    let memory = TransparentMemory::new();
    let mut writer = BytesWriter::with_options(FormatOptions::CSV, EmitOptions::new(), &memory).expect("valid alloc-only writer");
    writer
        .push([b"city".as_slice(), b"population".as_slice()])
        .expect("record is encodable");
    assert_eq!(writer.finish_vec().expect("finish"), b"city,population\n");

    let mut unquoted = BytesWriter::with_options(
        FormatOptions::CSV.quoting(coseva::config::Quoting::Never),
        EmitOptions::new(),
        &memory,
    )
    .expect("valid alloc-only writer");
    let error = unquoted
        .push([b"contains,delimiter".as_slice()])
        .expect_err("unquoted structural data must fail");
    assert_eq!(error.kind(), coseva::ErrorKind::Encode);
}

#[test]
fn alloc_only_record_writer_drop_pending_rolls_back_cleanly() {
    let memory = TransparentMemory::new();
    let mut writer = RecordWriter::<Csv>::new(EmitOptions::new(), &memory).expect("valid writer");
    let outlier = vec![b'x'; OUTLIER_BYTES];
    {
        let mut pending = writer.begin_record().expect("begin");
        pending.write_field(&outlier).expect("outlier field is accepted");
        // Drop without finishing -> rollback without failing writer.
    }
    drop(outlier);

    let mut pending = writer.begin_record().expect("begin after rollback");
    pending.write_field("after").expect("field");
    for chunk in pending.finish().expect("finish pending") {
        let _ = chunk.expect("chunk");
    }
    let tail = writer.finish().expect("finish").expect("bytes");
    assert_eq!(tail.first_slice(), b"after\n");
}

#[test]
fn alloc_only_slice_errors_keep_exact_positions() {
    let mut reader = SliceReader::with_options(b"ok\nbad\"quote\n", FormatOptions::CSV, ParseOptions::new().headers(Headers::None))
        .expect("valid options");
    let mut line = reader.next_line().expect("first record is valid").expect("first record exists");
    line.record().expect("first record is valid");
    let mut line = reader.next_line().expect("second record exists").expect("second record exists");
    let error = line.record().expect_err("second record contains an unexpected quote");
    assert_eq!(error.kind(), ErrorKind::UnexpectedQuote);
    assert_eq!(error.location().byte, 6);
    assert_eq!(error.location().line, 2);
}

#[test]
fn alloc_only_incremental_primitives_work() {
    let mut reader = ByteReader::with_options(FormatOptions::CSV, ParseOptions::new().headers(Headers::None)).expect("valid options");
    {
        let mut items = reader.push(b"a,b\nc").expect("push");
        let mut line = items
            .next_line()
            .expect("first record is complete")
            .expect("first record is complete");
        assert_eq!(line.record().expect("first record is valid").get(1), Some(&b"b"[..]));
        assert!(
            items.next_line().expect("the tail record is unterminated").is_none(),
            "the final record waits for the end of the stream"
        );
    }

    let mut items = reader.finish().expect("finish");
    let mut line = items.next_line().expect("final record is valid").expect("final record is valid");
    assert_eq!(line.record().expect("final record is valid").get(0), Some(&b"c"[..]));
    assert!(items.next_line().expect("the stream is exhausted").is_none());
}

#[test]
fn alloc_only_direct_owned_chunk_reads_work() {
    let options = || ParseOptions::new().headers(Headers::None);

    let mut bytes_reader = ByteReader::with_options(FormatOptions::CSV, options()).expect("valid options");
    let mut bytes = ByteRecord::new();
    {
        let mut items = bytes_reader.push(b"a,b\nc,d").expect("push");
        assert!(items.read_byte_record_into(&mut bytes).expect("first byte record"));
        assert_eq!(bytes.get(1), Some(&b"b"[..]));
        assert!(!items.read_byte_record_into(&mut bytes).expect("unterminated byte record waits"));
    }
    let mut items = bytes_reader.finish().expect("finish");
    assert!(items.read_byte_record_into(&mut bytes).expect("final byte record"));
    assert_eq!(bytes.get(1), Some(&b"d"[..]));
    assert!(!items.read_byte_record_into(&mut bytes).expect("exhausted"));

    let mut text_reader = ByteReader::with_options(FormatOptions::CSV, options()).expect("valid options");
    let mut text = TextRecord::new();
    {
        let mut items = text_reader.push(b"alpha,\xC3").expect("push");
        assert!(!items.read_text_record_into(&mut text).expect("split UTF-8 waits"));
    }
    {
        let mut items = text_reader.push(b"\xA9\n").expect("push");
        assert!(items.read_text_record_into(&mut text).expect("completed text record"));
        assert_eq!(text.get(1), Some("é"));
        assert!(!items.read_text_record_into(&mut text).expect("drained"));
    }

    let mut invalid_reader = ByteReader::with_options(FormatOptions::CSV, options()).expect("valid options");
    {
        let mut items = invalid_reader.push(b"alpha,\xC3").expect("push");
        assert!(
            !items
                .read_text_record_into(&mut text)
                .expect("incomplete UTF-8 is provisional before EOF")
        );
    }
    let mut items = invalid_reader.finish().expect("finish");
    let error = items
        .read_text_record_into(&mut text)
        .expect_err("incomplete UTF-8 is invalid at EOF");
    assert!(matches!(error.kind(), ErrorKind::InvalidUtf8(_)));
}

#[test]
fn alloc_only_projection_selects_fields() {
    let headers = ByteRecord::from(vec![b"city".to_vec(), b"population".to_vec()]);
    let projection = FieldProjection::from_headers(&headers, ["population", "city"]).expect("resolvable");
    let record = ByteRecord::from(vec![b"Boston".to_vec(), b"650706".to_vec()]);
    let fields: Vec<_> = record.project(&projection).collect();
    assert_eq!(fields, [Some(&b"650706"[..]), Some(&b"Boston"[..])]);
}

#[test]
fn alloc_only_predicate_filters_records() {
    let predicate = Predicate::equals("city", "Boston");
    let mut reader = SliceReader::with_options(
        b"city,population\nBoston,650706\nDenver,715522\nBoston,1\n",
        FormatOptions::CSV,
        ParseOptions::new().headers(Headers::FirstRecord),
    )
    .expect("valid alloc-only reader");

    let matched: Vec<ByteRecord> = reader
        .matching_byte_records(&predicate)
        .collect::<Result<_, _>>()
        .expect("valid CSV");

    // By content rather than by count: a predicate that matched everything, or
    // that resolved the name to the wrong column, would still return records.
    assert_eq!(matched.len(), 2);
    assert_eq!(matched[0].get(0), Some(&b"Boston"[..]));
    assert_eq!(matched[0].get(1), Some(&b"650706"[..]));
    assert_eq!(matched[1].get(0), Some(&b"Boston"[..]));
    assert_eq!(matched[1].get(1), Some(&b"1"[..]));
}

#[cfg(feature = "derive")]
#[derive(Debug, Eq, PartialEq, coseva::encoding::CsvDecode, coseva::encoding::CsvEncode)]
struct DerivedRow {
    city: String,
    population: u64,
}

#[cfg(feature = "derive")]
#[test]
fn alloc_only_derive_uses_core_paths() {
    let memory = TransparentMemory::new();
    let mut reader = SliceReader::with_options(b"Boston,650706\n", FormatOptions::CSV, ParseOptions::new().headers(Headers::None))
        .expect("valid alloc-only reader");
    let mut line = reader.next_line().expect("valid typed row").expect("one typed row");
    let row = line.decoded::<DerivedRow>().expect("valid typed row");
    assert_eq!(
        row,
        DerivedRow {
            city: "Boston".into(),
            population: 650_706,
        }
    );

    let mut writer = BytesWriter::with_options(FormatOptions::CSV, EmitOptions::new(), &memory).expect("valid alloc-only writer");
    writer.push_encoded(&row).expect("derived row is encodable");
    assert_eq!(writer.finish_vec().expect("finish"), b"Boston,650706\n");
}
