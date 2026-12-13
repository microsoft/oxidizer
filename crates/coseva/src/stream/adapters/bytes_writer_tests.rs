// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use core::num::NonZeroUsize;

use super::*;
use crate::config::{FieldCount, Quoting};
use crate::encoding::EncodeVisitor;
use crate::format::Csv;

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
fn each_encoding_surface_propagates_field_count_errors_and_remains_reusable() {
    let memory = bytesbuf::mem::GlobalPool::new();
    for surface in 0..8 {
        let mut writer = BytesWriter::<Csv>::new(EmitOptions::new().field_count(FieldCount::Exact(2)), &memory).unwrap();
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
        assert_eq!(error.kind(), ErrorKind::FieldCountMismatch { expected: 2, actual: 1 });
        assert!(writer.failure().is_none());
        writer.push(["valid", "row"]).unwrap();
        assert_eq!(writer.finish_vec().unwrap(), b"valid,row\n");
    }
}

#[test]
fn pending_guards_propagate_deferred_errors_without_collecting_a_partial_record() {
    let memory = bytesbuf::mem::GlobalPool::new();
    let mut writer = BytesWriter::with_options(FormatOptions::CSV.quoting(Quoting::Never), EmitOptions::new(), &memory).unwrap();
    writer.push(["kept"]).unwrap();
    let mut pending = writer.begin_record().unwrap();
    pending.write_field("bad,field").unwrap();
    pending.write_null().unwrap();
    assert!(format!("{pending:?}").contains("pending: PendingRecord"));
    assert_eq!(pending.finish().unwrap_err().kind(), ErrorKind::Encode);
    {
        let mut pending = writer.begin_record().unwrap();
        pending.write_field("discarded").unwrap();
    }
    writer.push(["after"]).unwrap();
    assert_eq!(writer.finish_string().unwrap(), "kept\nafter\n");
}

#[test]
fn terminal_failures_propagate_through_every_finish_conversion_and_pending_entry() {
    let memory = bytesbuf::mem::GlobalPool::new();
    for surface in 0..4 {
        let mut writer = BytesWriter::<Csv>::new(EmitOptions::new(), &memory).unwrap();
        core::mem::forget(writer.writer.push(["pending"]).unwrap());
        let error = match surface {
            0 => writer.finish_bytes().unwrap_err(),
            1 => writer.finish_vec().unwrap_err(),
            2 => writer.finish_string().unwrap_err(),
            _ => writer.begin_record().unwrap_err(),
        };
        assert_eq!(error.kind(), ErrorKind::Cancelled);
    }
}

#[test]
fn constructors_return_invalid_chunk_size_instead_of_panicking_or_allocating() {
    let memory = bytesbuf::mem::GlobalPool::new();
    let options = EmitOptions::new().output_chunk_size(NonZeroUsize::new(isize::MAX as usize + 1).unwrap());
    assert_eq!(
        BytesWriter::<Csv>::new(options, &memory).unwrap_err().kind(),
        ErrorKind::Configuration
    );
}
