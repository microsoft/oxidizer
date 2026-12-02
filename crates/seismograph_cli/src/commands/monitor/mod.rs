// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

mod allocation_ui;
mod app;
#[cfg(test)]
mod backend_tests;
mod cache_ui;
mod client;
mod data;
mod filter;
mod filter_index;
mod filter_ui;
mod formatting;
mod grid;
mod help;
mod help_content;
mod io_ui;
mod live_activity;
mod mimalloc_ui;
mod mouse;
mod native_ui;
mod offline;
mod panels;
mod primitive_ui;
#[cfg(test)]
mod profile;
mod runtime;
mod runtime_model_ui;
mod runtime_timeline;
mod snapshot;
mod table_ui;
mod task_events;
mod task_events_model_ui;
mod thread_ui;
mod ui;

use std::io::{IsTerminal, Write};
use std::path::PathBuf;
use std::time::{Duration, Instant};
use std::{fmt, io};

use clap::Args;
use crossterm::event::{self, DisableMouseCapture, EnableMouseCapture, Event, KeyEventKind, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;

/// Maximum delay before the terminal checks background workers.
///
/// One frame keeps worker completion responsive without redrawing unchanged
/// terminal content or spinning while the application is idle.
const BACKGROUND_POLL_INTERVAL: Duration = Duration::from_millis(16);
/// Redraw cadence for elapsed-time text while an operation is active.
///
/// A tenth of a second keeps the timer readable without repainting every
/// background-worker poll.
const BUSY_REDRAW_INTERVAL: Duration = Duration::from_millis(100);

/// Arguments for the live monitor TUI.
#[derive(Args, Clone, Copy, Debug)]
pub(crate) struct VerbArgs;

/// Arguments for inspecting a saved snapshot.
#[derive(Args, Debug)]
pub(crate) struct ViewArgs {
    /// Native .seismograph file to open without connecting to a process.
    #[arg(value_name = "SNAPSHOT-FILE")]
    pub(crate) snapshot_file: PathBuf,
}

/// Opens the offline snapshot TUI.
#[cfg_attr(coverage_nightly, coverage(off))]
pub(crate) fn view(args: ViewArgs) -> Result<(), Error> {
    let ViewArgs { snapshot_file } = args;
    // Open before entering raw mode so missing files also fail in redirected shells.
    let file = std::fs::File::open(&snapshot_file).map_err(|error| Error::snapshot_file(&snapshot_file, error))?;
    let app = app::App::offline(snapshot_file.clone());
    let loader = offline::Loader::start(snapshot_file, file)?;
    run_terminal(app, Some(loader))
}

/// Runs the live monitor TUI.
#[cfg_attr(coverage_nightly, coverage(off))]
pub(crate) fn verb(_args: VerbArgs) -> Result<(), Error> {
    run_terminal(app::App::with_io(seismograph_protocol::io::MonitorIo::new_native()), None)
}

#[cfg_attr(coverage_nightly, coverage(off))]
fn run_terminal(mut app: app::App, mut loader: Option<offline::Loader>) -> Result<(), Error> {
    let _terminal_guard = TerminalGuard::enter()?;
    let backend = CrosstermBackend::new(io::stdout());
    let mut terminal = Terminal::new(backend).map_err(Error::Io)?;
    terminal.clear().map_err(Error::Io)?;
    let _status_changed = app.refresh();
    let mut load_error = None;
    let mut redraw = true;
    let mut next_busy_redraw = app.io.instant();

    loop {
        if let Some(active) = &mut loader
            && let Some(result) = active.poll()
        {
            match result {
                Ok(snapshot) => app.finish_offline_load(snapshot),
                Err(error) => {
                    app.snapshot_error = Some(error.to_string());
                    app.status = "Snapshot loading failed; F1 explains unavailable data. q/Esc exits.".into();
                    load_error = Some(error);
                }
            }
            loader = None;
            redraw = true;
        }
        redraw |= app.poll_discovery();
        redraw |= app.poll_snapshot_capture();
        redraw |= app.poll_filter();
        redraw |= app.poll_recorder_statistics();
        redraw |= app.poll_recording_configuration();
        let now = app.io.instant();
        let busy = app.has_animated_status();
        if busy && now >= next_busy_redraw {
            redraw = true;
            next_busy_redraw = now.checked_add(BUSY_REDRAW_INTERVAL).unwrap_or(now);
        } else if !busy {
            next_busy_redraw = now;
        }
        if redraw {
            terminal.draw(|frame| app.draw(frame)).map_err(Error::Io)?;
            redraw = false;
        }
        let now = app.io.instant();
        let mut wait = app.next_refresh().saturating_duration_since(now).min(BACKGROUND_POLL_INTERVAL);
        if busy {
            wait = wait.min(next_busy_redraw.saturating_duration_since(now));
        }
        if event::poll(wait).map_err(Error::Io)? {
            match event::read().map_err(Error::Io)? {
                Event::Key(key) => {
                    if should_exit(&mut app, key) {
                        return load_error.map_or(Ok(()), Err);
                    }
                    redraw |= key.kind == KeyEventKind::Press;
                }
                Event::Mouse(mouse) => {
                    let size = terminal.size().map_err(Error::Io)?;
                    app.handle_mouse(mouse, ratatui::layout::Rect::new(0, 0, size.width, size.height));
                    redraw = true;
                }
                Event::Resize(_, _) => redraw = true,
                Event::FocusGained | Event::FocusLost | Event::Paste(_) => {}
            }
        }
        let now = app.io.instant();
        let next_refresh = app.next_refresh();
        redraw |= refresh_if_due(now, next_refresh, || app.refresh());
    }
}

fn refresh_is_due(now: Instant, next_refresh: Instant) -> bool {
    now >= next_refresh
}

fn refresh_if_due(now: Instant, next_refresh: Instant, refresh: impl FnOnce() -> bool) -> bool {
    refresh_is_due(now, next_refresh) && refresh()
}

fn should_exit(app: &mut app::App, key: crossterm::event::KeyEvent) -> bool {
    let control_c = key.code == crossterm::event::KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL);
    key.kind == KeyEventKind::Press && ((control_c && app.help.is_none()) || app.handle_key_with_modifiers(key.code, key.modifiers))
}

struct TerminalGuard<W: Write, D: FnMut() -> io::Result<()>> {
    output: W,
    disable_raw_mode: D,
}

impl TerminalGuard<io::Stdout, fn() -> io::Result<()>> {
    #[cfg_attr(coverage_nightly, coverage(off))]
    fn enter() -> Result<Self, Error> {
        if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
            return Err(Error::Io(io::Error::new(
                io::ErrorKind::Unsupported,
                "an interactive terminal is required",
            )));
        }
        enable_raw_mode().map_err(Error::Io)?;
        if let Err(error) = execute!(io::stdout(), EnterAlternateScreen, EnableMouseCapture) {
            let _ = execute!(io::stdout(), DisableMouseCapture);
            let _ = execute!(io::stdout(), LeaveAlternateScreen);
            let _ = disable_raw_mode();
            return Err(Error::Io(error));
        }
        Ok(Self {
            output: io::stdout(),
            disable_raw_mode,
        })
    }
}

impl<W: Write, D: FnMut() -> io::Result<()>> Drop for TerminalGuard<W, D> {
    #[cfg_attr(coverage_nightly, coverage(off))]
    fn drop(&mut self) {
        let _ = execute!(self.output, DisableMouseCapture);
        let _ = execute!(self.output, LeaveAlternateScreen);
        let _ = (self.disable_raw_mode)();
    }
}

/// Live monitor failure.
#[derive(Debug)]
pub(crate) enum Error {
    Io(io::Error),
    Model(seismograph_model::recording::Error),
    Protocol(seismograph_protocol::Error),
    #[cfg(test)]
    MemorySnapshot(seismograph_rallocator::Error),
    Remote(String),
    Clock(String),
    UnexpectedResponse,
    SnapshotFile {
        path: PathBuf,
        message: String,
    },
}

impl Error {
    fn snapshot_file(path: &std::path::Path, error: impl fmt::Display) -> Self {
        Self::SnapshotFile {
            path: path.to_owned(),
            message: error.to_string(),
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(formatter, "{error}"),
            Self::Model(error) => write!(formatter, "{error}"),
            Self::Protocol(error) => write!(formatter, "{error}"),
            #[cfg(test)]
            Self::MemorySnapshot(error) => write!(formatter, "invalid rallocator snapshot: {error}"),
            Self::Remote(message) => write!(formatter, "monitor rejected the request: {message}"),
            Self::Clock(message) => write!(formatter, "system clock failed: {message}"),
            Self::UnexpectedResponse => formatter.write_str("monitor returned an unexpected response"),
            Self::SnapshotFile { path, message } => write!(formatter, "failed to load snapshot '{}': {message}", path.display()),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Model(error) => Some(error),
            Self::Protocol(error) => Some(error),
            #[cfg(test)]
            Self::MemorySnapshot(error) => Some(error),
            Self::Remote(_) | Self::Clock(_) | Self::UnexpectedResponse | Self::SnapshotFile { .. } => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::error::Error as _;
    use std::io;
    use std::time::Duration;

    use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers};

    use super::{Error, TerminalGuard, app, refresh_if_due, refresh_is_due, should_exit};

    #[test]
    fn monitor_errors_have_specific_messages() {
        assert_eq!(
            [
                Error::Io(io::Error::from(io::ErrorKind::PermissionDenied)).to_string(),
                Error::Remote("denied".into()).to_string(),
                Error::Clock("before epoch".into()).to_string(),
                Error::UnexpectedResponse.to_string(),
            ],
            [
                "permission denied",
                "monitor rejected the request: denied",
                "system clock failed: before epoch",
                "monitor returned an unexpected response",
            ]
        );
    }

    #[test]
    fn monitor_error_sources_only_wrap_upstream_errors() {
        let io = Error::Io(io::Error::from(io::ErrorKind::BrokenPipe));
        let model = Error::Model(seismograph_model::recording::Error::InvalidProcessId);
        let protocol = Error::Protocol(seismograph_protocol::read_response(&mut &[][..]).unwrap_err());
        let memory = Error::MemorySnapshot(seismograph_rallocator::decode(b"invalid").unwrap_err());
        assert!(io.source().is_some());
        assert!(model.source().is_some());
        assert!(protocol.source().is_some());
        assert!(memory.source().is_some());
        assert_eq!(model.to_string(), "process ID must be greater than zero");
        assert!(!protocol.to_string().is_empty());
        assert!(!memory.to_string().is_empty());
        assert!(Error::Remote("denied".into()).source().is_none());
        assert!(Error::Clock("before epoch".into()).source().is_none());
        assert!(Error::UnexpectedResponse.source().is_none());
    }

    #[test]
    fn key_events_only_exit_for_pressed_quit_keys() {
        let event = |code, modifiers, kind| KeyEvent {
            code,
            modifiers,
            kind,
            state: KeyEventState::NONE,
        };
        assert_eq!(
            [
                event(KeyCode::Char('c'), KeyModifiers::CONTROL, KeyEventKind::Press),
                event(KeyCode::Char('q'), KeyModifiers::NONE, KeyEventKind::Press),
                event(KeyCode::Char('c'), KeyModifiers::NONE, KeyEventKind::Press),
                event(KeyCode::Char('q'), KeyModifiers::NONE, KeyEventKind::Release),
            ]
            .map(|key| should_exit(&mut app::App::new(), key)),
            [true, true, false, false]
        );
    }

    #[test]
    fn refresh_is_due_at_or_after_the_deadline() {
        let deadline = std::time::Instant::now();

        assert_eq!(
            [
                refresh_is_due(deadline.checked_sub(Duration::from_nanos(1)).unwrap(), deadline),
                refresh_is_due(deadline, deadline),
                refresh_is_due(deadline + Duration::from_nanos(1), deadline),
            ],
            [false, true, true]
        );
    }

    #[test]
    fn due_refresh_propagates_a_synchronous_redraw_request() {
        let deadline = std::time::Instant::now();
        let called = Cell::new(false);
        assert!(refresh_if_due(deadline, deadline, || {
            called.set(true);
            true
        }));
        assert!(called.get());

        called.set(false);
        assert!(!refresh_if_due(
            deadline.checked_sub(Duration::from_nanos(1)).unwrap(),
            deadline,
            || {
                called.set(true);
                true
            }
        ));
        assert!(!called.get());
    }

    #[test]
    fn idle_background_poll_does_not_request_a_redraw() {
        let mut app = app::App::new();

        assert!(!app.poll_discovery());
        assert!(!app.poll_snapshot_capture());
        assert!(!app.poll_filter());
        assert!(!app.poll_recorder_statistics());
        assert!(!app.poll_recording_configuration());
    }

    #[test]
    #[cfg_attr(all(miri, windows), ignore = "requires access to the Windows console")]
    fn terminal_guard_restores_terminal_when_dropped() {
        let mut output = Vec::new();
        let raw_mode_disabled = Cell::new(false);
        drop(TerminalGuard {
            output: &mut output,
            disable_raw_mode: || {
                raw_mode_disabled.set(true);
                Ok(())
            },
        });

        assert!(output.ends_with(b"\x1b[?1049l"));
        assert!(raw_mode_disabled.get());
    }
}
