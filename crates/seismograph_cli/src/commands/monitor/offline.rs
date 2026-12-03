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
        let worker_path = path.clone();
        // #[gamma::skip(literal.str_to_empty, literal.str_to_xyzzy, tag = "unobservable", reason = "The internal worker name only labels operating-system diagnostics.")]
        let worker = thread::Builder::new().name("seismograph-file".into());
        Self::start_with(path, |sender| {
            worker
                .spawn(move || {
                    let result = load(&worker_path, file);
                    // Quitting the viewer deliberately disconnects the receiver.
                    let _receiver_closed = sender.send(result);
                })
                .map(|_worker| ())
        })
    }

    fn start_with(path: PathBuf, spawn: impl FnOnce(Sender<LoadResult>) -> io::Result<()>) -> Result<Self, Error> {
        let (sender, receiver) = mpsc::channel();
        spawn(sender).map_err(|error| Error::snapshot_file(&path, error))?;
        Ok(Self { path, receiver })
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

    fn path(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!("offline-{}-{name}.seismograph", std::process::id()))
    }

    fn native_bytes(id: seismograph::snapshot::SourceId, data: &[u8]) -> Vec<u8> {
        crate::mimalloc_view::fixture::container(&[seismograph::snapshot::SourceSnapshot {
            id,
            name: "test".into(),
            schema_version: if id == seismograph_runtime::snapshot::source::ID {
                seismograph_runtime::snapshot::source::SCHEMA_VERSION
            } else {
                seismograph_rallocator::snapshot::SCHEMA_VERSION
            },
            data: data.to_vec(),
        }])
    }

    fn write(name: &str, bytes: &[u8]) -> PathBuf {
        let path = path(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, bytes).unwrap();
        path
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
        let error = Loader::start_with(path, |_| Err(io::Error::other("worker unavailable")))
            .err()
            .unwrap()
            .to_string();

        assert!(error.contains("cannot-start.seismograph"), "{error}");
        assert!(error.contains("worker unavailable"), "{error}");
    }

    #[test]
    fn a_metadata_failure_names_the_file_without_reading_it() {
        struct Unreadable;
        impl Read for Unreadable {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                panic!("metadata failure must stop loading before a read");
            }
        }

        let mut phases = Vec::new();
        let error = load_sized_reader(
            Path::new("cannot-measure.seismograph"),
            Unreadable,
            |_| Err(io::Error::other("metadata unavailable")),
            &mut |phase| phases.push(phase),
        )
        .err()
        .unwrap()
        .to_string();

        assert_eq!(phases.len(), 1);
        assert!(matches!(phases[0], super::super::snapshot::Phase::Read));
        assert!(error.contains("cannot-measure.seismograph"), "{error}");
        assert!(error.contains("metadata unavailable"), "{error}");
    }

    #[test]
    fn an_unrepresentable_file_length_is_reported_before_reading() {
        let reader = std::io::Cursor::new(b"not read");
        let path = Path::new("oversized.seismograph");
        let error = load_reader_with_progress(path, reader, u64::MAX, &mut |_| {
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
                snapshot.test.mimalloc.as_deref(),
                snapshot.test.native.as_deref(),
                snapshot.heap_error,
                snapshot.captured_at,
                snapshot.captured_instant,
            ),
            (Some(&payload), None, None, None, None),
        );
    }

    #[test]
    #[cfg_attr(miri, ignore = "requires filesystem access")]
    fn loads_native_allocator_file_without_inventing_a_capture_time() {
        let allocator = seismograph_rallocator::native::Snapshot::default();
        let mut data = vec![0; seismograph_rallocator::encoded_len(&allocator).unwrap()];
        seismograph_rallocator::encode(&allocator, &mut data).unwrap();
        let bytes = native_bytes(seismograph_rallocator::source::ID, &data);
        let path = write("native file with spaces", &bytes);
        let loader = Loader::start(path.clone(), File::open(&path).unwrap()).unwrap();
        let snapshot = loader.receiver.recv_timeout(std::time::Duration::from_secs(10)).unwrap().unwrap();
        assert_eq!(snapshot.model().capture().sources()[0].data, data);
        assert_eq!(
            (
                snapshot.native_heaps().is_some(),
                snapshot.allocations().is_some(),
                snapshot.heap_error,
                snapshot.captured_at,
                snapshot.captured_instant,
            ),
            (true, true, None, None, None),
        );
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    #[cfg_attr(miri, ignore = "requires filesystem access")]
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
            let path = write(name, &bytes);
            let error = load(&path, File::open(&path).unwrap()).err().unwrap().to_string();
            assert!(error.contains(&path.display().to_string()), "{error}");
            assert!(error.contains(expected), "{error}");
            std::fs::remove_file(path).unwrap();
        }
    }

    #[test]
    #[cfg_attr(miri, ignore = "requires filesystem access")]
    fn missing_file_fails_before_terminal_initialization() {
        let path = path("missing");
        let error = super::super::view(super::super::ViewArgs {
            snapshot_file: path.clone(),
        })
        .unwrap_err()
        .to_string();
        assert!(error.contains(&path.display().to_string()));
    }

    #[test]
    fn loader_reports_waiting_and_worker_failure() {
        let (sender, receiver) = mpsc::sync_channel(1);
        let loader = Loader {
            path: path("worker"),
            receiver,
        };
        assert!(loader.poll().is_none());
        drop(sender);
        assert!(loader.poll().unwrap().err().unwrap().to_string().contains("stopped unexpectedly"));
    }

    #[test]
    fn loader_returns_the_worker_result_before_reporting_disconnection() {
        let (sender, receiver) = mpsc::sync_channel(1);
        let path = path("completed-worker");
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
    #[cfg_attr(miri, ignore = "requires filesystem access")]
    fn file_loading_reports_ordered_progress_through_ready() {
        let bytes = native_bytes(seismograph::snapshot::SourceId::new(1), b"unknown source");
        let path = write("progress", &bytes);
        let mut phases = Vec::new();
        let snapshot = load_with_progress(&path, File::open(&path).unwrap(), &mut |phase| {
            phases.push(format!("{phase:?}"));
        })
        .unwrap();
        std::fs::remove_file(path).unwrap();

        assert_eq!(
            (
                phases,
                snapshot.native_heaps().is_none() && snapshot.mimalloc_heaps().is_none(),
                snapshot.allocations().is_none(),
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
                false,
                true,
                None,
                None,
            ),
        );
    }

    #[test]
    #[cfg_attr(coverage_nightly, coverage(off))] // Manual profiling, not an automated test.
    #[ignore = "requires SEISMOGRAPH_TEST_SNAPSHOT to name a large local capture"]
    fn large_file_load() {
        let path = PathBuf::from(std::env::var_os("SEISMOGRAPH_TEST_SNAPSHOT").unwrap());
        if std::env::var_os("SEISMOGRAPH_PROFILE_ALLOCATIONS").is_some() {
            super::super::profile::enable_allocations();
        }
        let started = std::time::Instant::now();
        let mut previous = None;
        let mut phase_started = started;
        let mut phase_sample = super::super::profile::Sample::now();
        let snapshot = load_with_progress(&path, File::open(&path).unwrap(), &mut |phase| {
            let sample = super::super::profile::Sample::now();
            if let Some(previous) = previous {
                println!(
                    "Phase {previous:?}: {:.3}s; {}",
                    phase_started.elapsed().as_secs_f64(),
                    sample.describe_since(&phase_sample)
                );
            }
            previous = Some(phase);
            phase_started = std::time::Instant::now();
            phase_sample = sample;
        })
        .unwrap();
        println!(
            "Loaded {} in {:.1}s: {} threads, {} total events, {} retained events, {} allocation hotspots",
            path.display(),
            started.elapsed().as_secs_f64(),
            snapshot.threads().threads.len(),
            snapshot.primitives().total_events,
            snapshot.threads().threads.iter().map(|thread| thread.retained_events).sum::<u64>(),
            snapshot.allocations().map_or(0, |allocations| allocations.hotspots.len()),
        );
        let index = snapshot.filter_index.as_ref().unwrap();
        let filter =
            super::super::filter::FilterSpec::parse("crate:performables", "", false, super::super::filter::RuntimeStackMode::Event)
                .unwrap();
        let filtering_started = std::time::Instant::now();
        let filtered = index.render(&filter);
        println!(
            "Filtered snapshot in {:.3}s: {} / {} events, {} unknown",
            filtering_started.elapsed().as_secs_f64(),
            filtered.model().selection().events.selected,
            filtered.model().selection().events.reported,
            filtered.model().selection().events.unknown,
        );
        assert!(filtered.model().selection().events.selected <= filtered.model().selection().events.reported);
        drop(filtered);
        let restored = index.render(&super::super::filter::FilterSpec::default());
        assert_eq!(
            (
                restored.model().selection(),
                restored.primitives().total_events,
                restored.primitives().lost_events
            ),
            (
                snapshot.model().selection(),
                snapshot.primitives().total_events,
                snapshot.primitives().lost_events
            ),
        );
        drop(restored);
        assert_eq!((snapshot.captured_at, snapshot.captured_instant), (None, None));
        let mut app = super::super::app::App::offline(path);
        app.finish_offline_load(snapshot);
        let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(180, 60)).unwrap();
        for tab in '1'..='9' {
            app.handle_key(crossterm::event::KeyCode::Char(tab));
            let render_started = std::time::Instant::now();
            terminal.draw(|frame| app.draw(frame)).unwrap();
            println!("Rendered snapshot tab {tab} in {:.3}s", render_started.elapsed().as_secs_f64());
        }
        assert!(app.handle_key(crossterm::event::KeyCode::Esc));
        let drop_started = std::time::Instant::now();
        drop(app);
        println!(
            "Drop view model: {:.3}s; end-to-end: {:.3}s",
            drop_started.elapsed().as_secs_f64(),
            started.elapsed().as_secs_f64()
        );
    }
}
