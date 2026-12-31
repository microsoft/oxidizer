// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Sans-I/O block-oriented CSV reading and writing.
//!
//! The core types in this module do not perform I/O:
//!
//! - [`ByteReader`] accepts caller-supplied byte chunks through
//!   [`ByteReader::push`] and yields [`ReaderItems`] operations. Drain each
//!   [`ReaderItems`] operation by calling your chosen read method until it
//!   returns `Ok(None)` (`next_line` / `next_matching_line`), `Ok(false)`
//!   (`read_byte_record_into` / `read_text_record_into`), or a fatal `Err`.
//! - [`RecordWriter`] encodes CSV records into pooled
//!   [`BytesView`](https://docs.rs/bytesbuf/latest/bytesbuf/struct.BytesView.html)
//!   chunks through [`RecordWriter::push`] and its typed or record variants.
//!   Drain each [`WriterChunks`] iterator until it returns `None`.
//!
//! If you drop an unfinished [`ReaderItems`] operation or [`WriterChunks`]
//! iterator, the owning session cancels with
//! [`ErrorKind::Cancelled`](crate::ErrorKind::Cancelled). Both
//! `ByteReader::finish` and `RecordWriter::finish` consume `self`. That
//! prevents pushes after end-of-stream at compile time.
//!
//! See [`adapters`] for ready-made integrations with slices, memory buffers,
//! and standard I/O traits.

pub mod adapters;
mod byte_reader;
mod chunk_buffer;
mod record_writer;
mod stream_core;

#[doc(inline)]
pub use byte_reader::{ByteReader, ReaderItems};
pub(crate) use record_writer::RecordCore;
#[doc(inline)]
pub use record_writer::{PendingRecord, RecordWriter, WriterChunks};
