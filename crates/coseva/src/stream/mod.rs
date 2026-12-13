// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Sans-I/O block-oriented CSV reading and writing.
//!
//! The core types in this module do not perform I/O:
//!
//! - [`ByteReader`] accepts caller-supplied byte chunks through
//!   [`ByteReader::push`] and yields [`ReaderItems`] operations. Drain each
//!   [`ReaderItems`] iterator until it returns `None`.
//! - [`RecordWriter`] encodes CSV records into pooled [`bytesbuf::BytesView`]
//!   chunks through [`RecordWriter::push`] and its typed or record variants.
//!   Drain each [`WriterChunks`] iterator until it returns `None`.
//!
//! If you drop an unfinished [`ReaderItems`] or [`WriterChunks`] iterator,
//! the owning session cancels with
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

pub use byte_reader::{ByteReader, ReaderItems};
pub(crate) use record_writer::RecordCore;
pub use record_writer::{PendingRecord, RecordWriter, WriterChunks};
