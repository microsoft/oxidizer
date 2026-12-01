// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::sync::Arc;

use duckdb::arrow::array::{ArrayBuilder, ArrayRef, UInt64Builder};
use duckdb::arrow::record_batch::RecordBatch;
use duckdb::{Appender, Connection};
use seismograph::recorder::event::Address;

use crate::Error;

// Bound temporary column storage independently of event count and stack depth.
const BATCH_SIZE: usize = 16_384;

pub(super) fn append<'a>(connection: &Connection, stacks: impl IntoIterator<Item = (u64, &'a [Address])>) -> Result<(), Error> {
    let mut appender = connection.appender("frames").map_err(Error::database)?;
    let mut columns = Columns::default();
    for (stack_id, stack) in stacks {
        for (frame_index, address) in stack.iter().enumerate() {
            columns.stack_id.append_value(stack_id);
            columns.frame_index.append_value(super::index(frame_index)?);
            columns.address.append_value(address.get());
            if columns.stack_id.len() == BATCH_SIZE {
                columns.append_batch(&mut appender)?;
            }
        }
    }
    columns.append_batch(&mut appender)?;
    appender.flush().map_err(|source| Error::caused("failed to flush frames", source))
}

#[derive(Default)]
struct Columns {
    stack_id: UInt64Builder,
    frame_index: UInt64Builder,
    address: UInt64Builder,
}

impl Columns {
    fn append_batch(&mut self, appender: &mut Appender<'_>) -> Result<(), Error> {
        let len = self.stack_id.len();
        if len == 0 {
            return Ok(());
        }
        let columns: [(&str, ArrayRef); 3] = [
            ("stack_id", Arc::new(self.stack_id.finish())),
            ("frame_index", Arc::new(self.frame_index.finish())),
            ("address", Arc::new(self.address.finish())),
        ];
        let batch = RecordBatch::try_from_iter(columns).map_err(|source| Error::caused("failed to build frames batch", source))?;
        appender.append_record_batch(batch).map_err(Error::database)
    }
}
