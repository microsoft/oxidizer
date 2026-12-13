// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use core::mem;

use bytesbuf::mem::GlobalPool;

use super::*;
use crate::format::Csv;

#[test]
fn terminal_failures_propagate_through_every_finish_conversion_and_pending_entry() {
    let memory = GlobalPool::new();
    for surface in 0..4 {
        let mut writer = BytesWriter::<Csv>::new(EmitOptions::new(), &memory).unwrap();
        mem::forget(writer.writer.push(["pending"]).unwrap());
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
fn pending_bytes_record_debug_reports_pending_field_count() {
    let memory = GlobalPool::new();
    let mut writer = BytesWriter::<Csv>::new(EmitOptions::new(), &memory).unwrap();
    let mut pending = writer.begin_record().unwrap();
    pending.write_field("alpha").unwrap();
    pending.write_null().unwrap();
    let debug = format!("{pending:?}");
    assert!(debug.contains("pending_fields: 2"), "unexpected debug output: {debug}");
    pending.finish().unwrap();
}
