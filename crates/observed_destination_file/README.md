<div align="center">
 <img src="https://media.githubusercontent.com/media/microsoft/oxidizer/refs/heads/main/crates/observed_destination_file/logo.png" alt="Observed Destination File Logo" width="96">

# Observed Destination File

[![crate.io](https://img.shields.io/crates/v/observed_destination_file.svg)](https://crates.io/crates/observed_destination_file)
[![docs.rs](https://docs.rs/observed_destination_file/badge.svg)](https://docs.rs/observed_destination_file)
[![MSRV](https://img.shields.io/crates/msrv/observed_destination_file)](https://crates.io/crates/observed_destination_file)
[![CI](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml/badge.svg)](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml)
[![Coverage](https://codecov.io/gh/microsoft/oxidizer/graph/badge.svg?token=FCUG0EL5TI)](https://codecov.io/gh/microsoft/oxidizer)
[![License](https://img.shields.io/badge/license-MIT-blue.svg)](https://github.com/microsoft/oxidizer/blob/main/LICENSE)
<a href="https://github.com/microsoft/oxidizer"><img src="https://raw.githubusercontent.com/microsoft/oxidizer/refs/heads/main/logo.svg" alt="This crate was developed as part of the Oxidizer project" width="20"></a>

</div>

Rotating file log destination with a background writer thread.

[`rolling_file_logs`][__link0] creates a destination that writes logs to a file and
rotates that file by size. The active file is the file at the configured
path, and it receives new records. At rotation, the destination renames the
active file with a timestamp suffix, for example `app.log.20260518T094500`,
and starts a new active file at the same path. The destination keeps rotated
files by age or by count, and it can compress them with gzip, which adds
`.gz` to their names.

The `test-util` feature adds the `fakes` module. Its fake writer replaces
the native file system in tests, through the `writer_opener` method of the
destination builder.

Internally, log records pass through a bounded
[`performables`][__link1] channel to a background thread.
That thread formats records and writes them to the file. Sending can wait for
an internal mutex, but does not wait for queue capacity. When the channel is
full, the newest records are dropped. The worker periodically reports drops
in the destination output.

## Behavior and quirks

* [`rolling_file_logs`][__link2] opens the active file only when the destination is
  registered (when `RollingFileLogDestination::register` is called). It
  appends to existing contents, and it rotates the file when its size
  exceeds the configured byte limit. Rotation retention can be based on
  file count ([`Retention::MaxFiles`][__link3]) or age ([`Retention::Age`][__link4]), and rotated
  files can be compressed.
  Rotation is checked as buffered writes reach the rotating writer. Each
  write ends between records, so rotation never splits a record across two
  files. A file can exceed the limit by a write batch or an oversized record.
  Known issue: `file-rotate` 0.9.0 ignores errors when it opens the active
  file, and it panics when it cannot create the parent directory. Thus,
  registration can succeed without a usable output file. A future
  `file-rotate` version is expected to fix this.
* Logging is asynchronous. The emit path clones the SDK log record and
  attempts a non-blocking send to a bounded channel. If that channel is full
  or disconnected, the newest record is dropped and the caller is not
  blocked. Dropped records are counted and periodically written by the
  worker thread to the destination output as a warning like
  `dropped 42 events since 2026-05-18T09:45:00.000000000Z`.
* The background worker writes records in bounded batches. After receiving a
  record it drains a limited portion of already queued records before
  returning to control messages, so `force_flush`, `shutdown`, and resource
  updates stay responsive under sustained logging. A `force_flush` writes only
  the records queued when the worker starts it.
* A record wakes the worker only when the worker waits for records. After a
  batch that empties the queue, the worker pauses for the `batch_delay`
  builder option, 1 ms by default. New records collect during the pause and
  do not wake the worker, so that it writes them in one batch. This saves most
  of the wake-ups of the worker thread, and each wake-up costs system calls. A
  `force_flush`, a shutdown, a resource update, a full queue, or a due
  automatic flush ends the pause at once. On Windows, a pause can last until
  the next tick of the system timer, about 16 ms at the default timer
  resolution. Set `batch_delay` to zero to turn the pause off.
* The destination buffers formatted bytes on the worker thread to coalesce
  small writes. Use the `buffer_size` builder option to change it,
  or zero to disable buffering. Pending
  bytes reach the file when the buffer fills, at `flush_interval`,
  on `force_flush`, or on shutdown. The worker wakes to flush even
  when logging stops; continued logging does not postpone the deadline.
  Automatic flushes skip empty buffers and do not add work to the emit path.
  Timing depends on worker scheduling and I/O; flushing makes bytes visible
  to the operating system but does not guarantee durable storage.
* [`LogProcessor::force_flush`][__link5]
  sends a control message to the worker and waits for an acknowledgement.
  The wait is bounded by the `flush_ack_timeout` builder option.
  A timeout, stopped worker, or write/flush failure is returned
  as an `InternalFailure`.
* Write errors and automatic flush errors cannot be returned to the
  original sink. The worker remembers the first such error and reports it
  from the next `force_flush` or shutdown. Errors that happen while draining
  for that flush are returned by the same operation. The stored error is
  reported once.
  A failed write may have committed an unknown prefix. Its remaining buffered
  batch is discarded rather than replayed, avoiding duplicate log bytes at the
  cost of losing unwritten records in that batch. Later records can still be
  written. A downstream flush-only failure does not replay written bytes.
* Shutdown requests a final drain and flush, waits for acknowledgement up to
  the supplied timeout, then joins the writer thread. A stopped or panicked
  worker, poisoned worker mutex, or write/flush failure is reported as an
  `InternalFailure`. If the wait expires, shutdown returns `Timeout` without
  joining; the worker thread and file handle may remain alive until I/O
  completes. Subsequent shutdown and flush calls are no-ops, even after a
  timeout or failure, and new log records are ignored.
* The resource header is printed before the first log record. If the SDK
  resource changes later, the header is printed again before the next record.


<hr/>
<sub>
This crate was developed as part of <a href="https://github.com/microsoft/oxidizer">The Oxidizer Project</a>. Browse this crate's <a href="https://github.com/microsoft/oxidizer/tree/main/crates/observed_destination_file">source code</a>.
</sub>

 [__cargo_doc2readme_dependencies_info]: ggGmYW0CYXZlMC43LjNhdIQbPTp3K12xoq0biX-aGTYyb3AbSoAMzPxstf0bSr3SkQYGI9thYvRhcoQbHsOPO5NkcQwbYC9l2ooJpdsbeSAZQngikpcb4lXfVy_yQfxhZIKCeBlvYnNlcnZlZF9kZXN0aW5hdGlvbl9maWxlZTAuMi4ygnFvcGVudGVsZW1ldHJ5X3Nka2YwLjMzLjE
 [__link0]: https://docs.rs/observed_destination_file/0.2.2/observed_destination_file/?search=rolling_file_logs
 [__link1]: https://docs.rs/performables/
 [__link2]: https://docs.rs/observed_destination_file/0.2.2/observed_destination_file/?search=rolling_file_logs
 [__link3]: https://docs.rs/observed_destination_file/0.2.2/observed_destination_file/?search=Retention::MaxFiles
 [__link4]: https://docs.rs/observed_destination_file/0.2.2/observed_destination_file/?search=Retention::Age
 [__link5]: https://docs.rs/opentelemetry_sdk/0.33.1/opentelemetry_sdk/?search=logs::LogProcessor::force_flush
