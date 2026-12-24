// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread;

use super::Error;
use super::data::CapturedSnapshot;

type LoadResult = Result<Box<CapturedSnapshot>, Error>;

pub(super) struct Loader {
    path: PathBuf,
    receiver: Receiver<LoadResult>,
}

impl Loader {
    pub(super) fn start(path: PathBuf, file: File) -> Result<Self, Error> {
        // #[gamma::skip(literal.str_to_empty, literal.str_to_xyzzy, tag = "unobservable", reason = "The internal worker name only labels operating-system diagnostics.")]
        Self::start_with(path, "seismograph-file", move |path| load(path, file))
    }

    /// Starts one load worker and delivers its terminal result to the viewer.
    fn start_with(
        path: PathBuf,
        worker_name: &'static str,
        load: impl FnOnce(&Path) -> LoadResult + Send + 'static,
    ) -> Result<Self, Error> {
        let worker_path = path.clone();
        Self::start_with_spawner(path, move |sender| {
            thread::Builder::new()
                .name(worker_name.into())
                .spawn(move || {
                    let result = load(&worker_path);
                    // Quitting the viewer deliberately disconnects the receiver.
                    let _receiver_closed = sender.send(result);
                })
                .map(|_worker| ())
        })
    }

    fn start_with_spawner(path: PathBuf, spawn: impl FnOnce(Sender<LoadResult>) -> io::Result<()>) -> Result<Self, Error> {
        let (sender, receiver) = mpsc::channel();
        spawn(sender).map_err(|error| Error::snapshot_file(&path, error))?;
        Ok(Self { path, receiver })
    }

    #[cfg(test)]
    pub(super) fn start_reader(path: PathBuf, reader: impl Read + Send + 'static, length: u64) -> Result<Self, Error> {
        Self::start_with(path, "seismograph-file-test", move |path| {
            load_sized_reader(path, reader, |_| Ok(length), &mut |_| {})
        })
    }

    pub(super) fn poll(&self) -> Option<LoadResult> {
        match self.receiver.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err(Error::snapshot_file(&self.path, "snapshot loader stopped unexpectedly"))),
        }
    }
}

fn load(path: &Path, file: File) -> Result<Box<CapturedSnapshot>, Error> {
    load_with_progress(path, file, &mut |_| {})
}

fn load_with_progress(path: &Path, file: File, progress: &mut impl FnMut(super::snapshot::Phase)) -> Result<Box<CapturedSnapshot>, Error> {
    load_sized_reader(path, file, |file| file.metadata().map(|metadata| metadata.len()), progress)
}

fn load_sized_reader<R: Read>(
    path: &Path,
    reader: R,
    length: impl FnOnce(&R) -> io::Result<u64>,
    progress: &mut impl FnMut(super::snapshot::Phase),
) -> LoadResult {
    progress(super::snapshot::Phase::Read);
    let length = length(&reader).map_err(|error| Error::snapshot_file(path, error))?;
    load_reader_with_progress(path, reader, length, progress)
}

// The length parameter is only a capacity hint; read_to_end grows the buffer.
// #[gamma::skip(parameter.default_shadow)]
fn load_reader_with_progress(
    path: &Path,
    mut reader: impl Read,
    length: u64,
    progress: &mut impl FnMut(super::snapshot::Phase),
) -> Result<Box<CapturedSnapshot>, Error> {
    use super::snapshot::Phase;
    let mut bytes = Vec::new();
    usize::try_from(length)
        .map_err(|error| Error::snapshot_file(path, error))
        .and_then(|length| bytes.try_reserve_exact(length).map_err(|error| Error::snapshot_file(path, error)))?;
    reader.read_to_end(&mut bytes).map_err(|error| Error::snapshot_file(path, error))?;
    progress(Phase::DecodeContainer);
    let decoded = seismograph::snapshot::decode(&bytes).map_err(|error| Error::snapshot_file(path, error))?;
    // The native decoder owns its data. Release the large input before building summaries.
    progress(Phase::ReleaseInput);
    drop(bytes);
    super::snapshot::prepare_with_progress(decoded, progress).map_err(|error| Error::snapshot_file(path, error))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct UnexpectedRead;

    impl Read for UnexpectedRead {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            panic!("the loader must reject this input before reading");
        }
    }

    fn native_bytes(id: seismograph::snapshot::SourceId, data: &[u8]) -> Vec<u8> {
        crate::mimalloc_view::fixture::container(&[seismograph::snapshot::SourceSnapshot::new(
            id,
            "test",
            if id == seismograph_runtime::snapshot::source::ID {
                seismograph_runtime::snapshot::source::SCHEMA_VERSION
            } else {
                seismograph_rallocator::snapshot::SCHEMA_VERSION
            },
        )
        .data(data.to_vec())])
    }

    #[test]
    fn a_reader_failure_keeps_the_input_path_and_does_not_start_decoding() {
        struct FailedRead;

        impl Read for FailedRead {
            fn read(&mut self, _buffer: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::Error::other("scripted read failure"))
            }
        }

        let error = load_reader_with_progress(Path::new("broken.seismograph"), FailedRead, 0, &mut |_| {
            panic!("a failed read must not start decoding");
        })
        .err()
        .unwrap()
        .to_string();

        assert!(error.contains("broken.seismograph"), "{error}");
        assert!(error.contains("scripted read failure"), "{error}");
    }

    #[test]
    fn a_loader_spawn_failure_names_the_file() {
        let path = PathBuf::from("cannot-start.seismograph");
        let error = Loader::start_with_spawner(path, |_| Err(io::Error::other("worker unavailable")))
            .err()
            .unwrap()
            .to_string();

        assert_eq!(error, "failed to load snapshot 'cannot-start.seismograph': worker unavailable");
    }

    #[test]
    fn a_metadata_failure_names_the_file_without_reading_it() {
        let mut phases = Vec::new();
        let error = load_sized_reader(
            Path::new("cannot-measure.seismograph"),
            UnexpectedRead,
            |_| Err(io::Error::other("metadata unavailable")),
            &mut |phase| phases.push(phase),
        )
        .err()
        .unwrap()
        .to_string();

        assert_eq!(phases.len(), 1);
        assert!(matches!(phases[0], super::super::snapshot::Phase::Read));
        assert_eq!(error, "failed to load snapshot 'cannot-measure.seismograph': metadata unavailable");
    }

    #[test]
    fn an_unrepresentable_file_length_is_reported_before_reading() {
        let path = Path::new("oversized.seismograph");
        let error = load_reader_with_progress(path, UnexpectedRead, u64::MAX, &mut |_| {
            panic!("an unrepresentable capacity must not start decoding");
        })
        .err()
        .unwrap();

        assert!(error.to_string().contains("oversized.seismograph"));
        assert!(
            error
                .to_string()
                .contains(if usize::BITS == 64 { "capacity" } else { "out of range" })
        );
    }

    #[test]
    fn loads_mimalloc_container_without_changing_backend_state_or_capture_time() {
        let payload = crate::mimalloc_view::fixture::snapshot();
        let bytes = crate::mimalloc_view::fixture::container(&[crate::mimalloc_view::fixture::source(&payload)]);
        let snapshot = load_reader_with_progress(
            Path::new("mimalloc.seismograph"),
            std::io::Cursor::new(&bytes),
            u64::try_from(bytes.len()).unwrap(),
            &mut |_| {},
        )
        .unwrap();

        assert_eq!(
            snapshot.model().capture().sources()[0].data,
            seismograph::snapshot::decode(&bytes).unwrap().sources[0].data,
        );
        assert_eq!(
            (
                snapshot.mimalloc_heaps().map(|heaps| heaps.summary().source().session_id()),
                snapshot.native_heaps().is_some(),
                snapshot.heap_error,
                snapshot.captured_at,
                snapshot.captured_instant,
            ),
            (Some(payload.header.session_id), false, None, None, None),
        );
    }

    #[test]
    fn loads_native_allocator_file_without_inventing_a_capture_time() {
        let allocator = seismograph_rallocator::native::Snapshot::default();
        let mut data = vec![0; seismograph_rallocator::encoded_len(&allocator).unwrap()];
        seismograph_rallocator::encode(&allocator, &mut data).unwrap();
        let bytes = native_bytes(seismograph_rallocator::source::ID, &data);
        let path = PathBuf::from("native file with spaces.seismograph");
        let length = u64::try_from(bytes.len()).unwrap();
        let loader = Loader::start_reader(path, io::Cursor::new(bytes), length).unwrap();
        let snapshot = loader.receiver.recv_timeout(std::time::Duration::from_secs(10)).unwrap().unwrap();
        assert_eq!(snapshot.model().capture().sources()[0].data, data);
        let has_native = snapshot.native_heaps().is_some();
        let records_empty = snapshot.model().allocations().records().len() == 0;
        assert_eq!(
            (
                has_native,
                records_empty,
                snapshot.heap_error,
                snapshot.captured_at,
                snapshot.captured_instant,
            ),
            (true, true, None, None, None),
        );
    }

    #[test]
    fn bad_container_and_sources_report_the_input_path() {
        for (name, bytes, expected) in [
            ("bad-container", b"not a snapshot".to_vec(), "malformed"),
            (
                "bad-allocator",
                native_bytes(seismograph_rallocator::source::ID, b"invalid"),
                "invalid allocator source payload",
            ),
            (
                "bad-runtime",
                native_bytes(seismograph_runtime::snapshot::source::ID, b"invalid"),
                "invalid runtime source payload",
            ),
        ] {
            let path = PathBuf::from(format!("{name}.seismograph"));
            let error = load_sized_reader(
                &path,
                io::Cursor::new(bytes),
                |reader| Ok(u64::try_from(reader.get_ref().len()).unwrap()),
                &mut |_| {},
            )
            .err()
            .unwrap()
            .to_string();
            assert!(error.contains(&path.display().to_string()), "{error}");
            assert!(error.contains(expected), "{error}");
        }
    }

    #[test]
    fn missing_file_fails_before_terminal_initialization() {
        let path = PathBuf::from("missing.seismograph");
        let error = super::super::view_with(
            super::super::ViewArgs {
                snapshot_file: path.clone(),
            },
            |_| Err(io::Error::other("injected open failure")),
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains(&path.display().to_string()));
    }

    #[test]
    fn loader_reports_waiting_and_worker_failure() {
        let (sender, receiver) = mpsc::sync_channel(1);
        let loader = Loader {
            path: PathBuf::from("worker.seismograph"),
            receiver,
        };
        assert!(loader.poll().is_none());
        drop(sender);
        assert!(loader.poll().unwrap().err().unwrap().to_string().contains("stopped unexpectedly"));
    }

    #[test]
    fn loader_returns_the_worker_result_before_reporting_disconnection() {
        let (sender, receiver) = mpsc::sync_channel(1);
        let path = PathBuf::from("completed-worker.seismograph");
        let loader = Loader {
            path: path.clone(),
            receiver,
        };
        sender.send(Err(Error::snapshot_file(&path, "invalid source"))).unwrap();
        drop(sender);

        assert_eq!(
            loader.poll().unwrap().err().unwrap().to_string(),
            Error::snapshot_file(&path, "invalid source").to_string(),
        );
    }

    #[test]
    fn file_loading_reports_ordered_progress_through_ready() {
        let bytes = native_bytes(seismograph::snapshot::SourceId::new(1), b"unknown source");
        let path = PathBuf::from("progress.seismograph");
        let mut phases = Vec::new();
        let snapshot = load_sized_reader(
            &path,
            io::Cursor::new(bytes),
            |reader| Ok(u64::try_from(reader.get_ref().len()).unwrap()),
            &mut |phase| phases.push(format!("{phase:?}")),
        )
        .unwrap();

        assert_eq!(
            (
                phases,
                snapshot.native_heaps().is_none() && snapshot.mimalloc_heaps().is_none(),
                snapshot.model().allocations().records().len() == 0,
                snapshot.heap_error.is_some(),
                snapshot.captured_at,
                snapshot.captured_instant,
            ),
            (
                [
                    "Read",
                    "DecodeContainer",
                    "ReleaseInput",
                    "Model",
                    "AllocationIndex",
                    "Symbols",
                    "IndexStacks",
                    "Ready",
                ]
                .map(String::from)
                .to_vec(),
                true,
                true,
                true,
                None,
                None,
            ),
        );
    }
}
