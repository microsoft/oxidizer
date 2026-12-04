// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Native writer creation boundary, replaced by memory-backed writers in tests.

use std::io::{self, Write};
use std::path::Path;

use file_rotate::compression::Compression;
use file_rotate::suffix::AppendTimestamp;
use file_rotate::{ContentLimit, FileRotate};

use crate::Retention;

/// Opens native output writers; tests substitute the registration/I/O boundary.
#[cfg_attr(
    any(test, feature = "test-util"),
    fakeable::fakeable(fake_impl = crate::file_writer::fakes::FakeFileWriterOpener)
)]
#[derive(Debug, Clone)]
pub(crate) struct FileWriterOpener;

#[cfg_attr(any(test, feature = "test-util"), fakeable::fakeable)]
impl FileWriterOpener {
    pub(crate) fn new() -> Self {
        Self
    }

    #[expect(
        clippy::unused_self,
        reason = "Instance methods allow fakeable to substitute writer creation in tests"
    )]
    #[expect(
        clippy::unnecessary_wraps,
        reason = "Matches the fallible writer-open boundary, including injected open failures"
    )]
    pub(crate) fn open_rolling(
        &self,
        path: &Path,
        max_file_size: usize,
        retention: Retention,
        compression: bool,
    ) -> io::Result<Box<dyn Write + Send>> {
        let suffix = AppendTimestamp::default(retention.to_rotation_limit());
        let limit = ContentLimit::BytesSurpassed(max_file_size);
        let compression = if compression { Compression::OnRotate(0) } else { Compression::None };
        Ok(Box::new(FileRotate::new(path, suffix, limit, compression, None)))
    }
}

/// Memory-backed replacement for the files that destinations open.
#[cfg(any(test, feature = "test-util"))]
pub mod fakes {
    use std::io::{self, ErrorKind, Write};
    use std::path::{Path, PathBuf};

    use performables::arc::Arc;
    use performables::sync::mutex::Mutex;

    use crate::Retention;

    /// Records how a destination opens its output and keeps that output in memory.
    ///
    /// Pass it to the `writer_opener` method of a destination builder in place of
    /// the native file system. Clones and all writers that it opens share one stream,
    /// regardless of the path. The fake does not rotate or compress output.
    #[derive(Debug, Clone)]
    pub struct FakeFileWriterOpener {
        contents: Arc<Mutex<Vec<u8>>>,
        calls: Arc<Mutex<Vec<OpenCall>>>,
        open_error: Option<ErrorKind>,
    }

    impl FakeFileWriterOpener {
        /// Creates a fake whose output starts with `contents`, as an existing file does.
        #[must_use]
        pub fn new(contents: &str) -> Self {
            Self {
                contents: Arc::new(Mutex::new(contents.as_bytes().to_vec())),
                calls: Arc::new(Mutex::new(Vec::new())),
                open_error: None,
            }
        }

        /// Makes each open attempt fail with an I/O error of this kind.
        ///
        /// The fake still records the attempt in [`calls`](Self::calls).
        #[must_use]
        pub fn open_error(mut self, error: ErrorKind) -> Self {
            self.open_error = Some(error);
            self
        }

        /// Returns the current output as text.
        ///
        /// Invalid UTF-8 sequences become `U+FFFD`.
        #[must_use]
        pub fn output(&self) -> String {
            String::from_utf8_lossy(&self.contents.lock()).into_owned()
        }

        /// Returns the open attempts, oldest first.
        #[must_use]
        pub fn calls(&self) -> Vec<OpenCall> {
            self.calls.lock().clone()
        }

        pub(crate) fn open_rolling(
            &self,
            path: &Path,
            max_file_size: usize,
            retention: Retention,
            compression: bool,
        ) -> io::Result<Box<dyn Write + Send>> {
            self.calls.lock().push(OpenCall {
                path: path.to_path_buf(),
                max_file_size,
                retention,
                compression,
            });
            if let Some(error) = self.open_error {
                return Err(error.into());
            }
            Ok(Box::new(MemoryWriter(Arc::clone(&self.contents))))
        }
    }

    /// An open attempt and the options that the destination passed with it.
    ///
    /// The fake records these options but does not apply rotation or compression.
    #[derive(Debug, Clone, PartialEq, Eq)]
    #[non_exhaustive]
    pub struct OpenCall {
        /// The configured path of the active file.
        pub path: PathBuf,
        /// The configured rotation size limit in bytes.
        pub max_file_size: usize,
        /// The configured retention limit for rotated files.
        pub retention: Retention,
        /// Whether the destination compresses rotated files.
        pub compression: bool,
    }

    /// Appends every write to the shared output of the opener. Flushing has no effect.
    struct MemoryWriter(Arc<Mutex<Vec<u8>>>);

    impl Write for MemoryWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().write(buf)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
}
