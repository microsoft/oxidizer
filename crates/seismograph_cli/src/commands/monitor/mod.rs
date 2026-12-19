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
mod runtime;
mod runtime_model_ui;
mod runtime_timeline;
mod snapshot;
mod table_ui;
mod task_events;
mod task_events_model_ui;
#[cfg(test)]
mod test_ui;
mod thread_ui;
mod ui;

use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use std::{fmt, io};

use clap::Args;
use crossterm::event::{self, DisableMouseCapture, EnableMouseCapture, Event, KeyEventKind, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode};
use ratatui::Terminal;
use ratatui::backend::{Backend, CrosstermBackend};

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
    view_with(args, |path| std::fs::File::open(path))
}

fn view_with(args: ViewArgs, open: impl FnOnce(&Path) -> io::Result<std::fs::File>) -> Result<(), Error> {
    let ViewArgs { snapshot_file } = args;
    // Open before entering raw mode so missing files also fail in redirected shells.
    let file = open(&snapshot_file).map_err(|error| Error::snapshot_file(&snapshot_file, error))?;
    let terminal = NativeTerminal::enter()?;
    let app = app::App::offline(snapshot_file.clone());
    // #[gamma::skip(try.propagate_to_unwrap, tag = "unreachable", reason = "Loader::start fails only when the operating system refuses to create its worker thread; thread creation failure is not deterministically injectable here.")]
    let loader = offline::Loader::start(snapshot_file, file)?;
    run_terminal(app, SnapshotLoad::Pending(loader), terminal)
}

/// Runs the live monitor TUI.
#[cfg_attr(coverage_nightly, coverage(off))]
pub(crate) fn verb(_args: VerbArgs) -> Result<(), Error> {
    run_terminal(
        app::App::with_io(seismograph_protocol::io::MonitorIo::new_native()),
        SnapshotLoad::<offline::Loader>::Complete,
        NativeTerminal::enter()?,
    )
}

enum SnapshotLoad<L> {
    Pending(L),
    Complete,
}

#[cfg_attr(coverage_nightly, coverage(off))]
fn run_terminal<A: TerminalApplication, L: SnapshotLoader, T: TerminalRuntime>(
    mut app: A,
    mut loader: SnapshotLoad<L>,
    mut terminal: T,
) -> Result<(), Error> {
    let _status_changed = app.refresh();
    let mut load_error = None;
    let mut redraw = true;
    let mut next_busy_redraw = app.instant();

    loop {
        if let SnapshotLoad::Pending(active) = &mut loader
            && let Some(result) = active.poll()
        {
            match result {
                Ok(snapshot) => app.finish_offline_load(snapshot),
                Err(error) => {
                    app.finish_offline_error(error.to_string());
                    load_error = Some(error);
                }
            }
            // #[gamma::skip(stmt.delete_assign, tag = "equivalent", reason = "SnapshotLoader produces one terminal result; retaining the exhausted loader only repeats poll calls that return None and cannot change application state.")]
            loader = SnapshotLoad::Complete;
            redraw = true;
        }
        redraw |= app.poll_discovery();
        redraw |= app.poll_snapshot_capture();
        redraw |= app.poll_filter();
        redraw |= app.poll_recorder_statistics();
        redraw |= app.poll_recording_configuration();
        let now = app.instant();
        let busy = app.has_animated_status();
        if busy && now >= next_busy_redraw {
            redraw = true;
            next_busy_redraw = now.checked_add(BUSY_REDRAW_INTERVAL).unwrap_or(now);
        } else if !busy {
            next_busy_redraw = now;
        }
        if redraw {
            terminal.draw(&mut app).map_err(Error::Io)?;
            // bool::default() is false, identical to this assignment.
            // #[gamma::skip(assign_value.default, reason = "The Default value of bool is false, so replacing this assignment preserves the exact state.")]
            redraw = false;
        }
        let now = app.instant();
        let mut wait = app.next_refresh().saturating_duration_since(now).min(BACKGROUND_POLL_INTERVAL);
        if busy {
            wait = wait.min(next_busy_redraw.saturating_duration_since(now));
        }
        // #[gamma::skip(cond.always_false, tag = "nontermination", reason = "Replacing either event readiness or the exit decision with false makes the loop permanently unable to observe or honor a quit key.")]
        // #[gamma::skip(cond.negate, tag = "nontermination", reason = "Negating event readiness or the exit decision can ignore the scripted quit event forever; readiness negation can also read without an event.")]
        if terminal.poll(wait).map_err(Error::Io)? {
            match terminal.read().map_err(Error::Io)? {
                Event::Key(key) => {
                    if app.should_exit(key) {
                        return load_error.map_or(Ok(()), Err);
                    }
                    redraw |= key.kind == KeyEventKind::Press;
                }
                Event::Mouse(mouse) => {
                    let area = terminal.area().map_err(Error::Io)?;
                    app.handle_mouse(mouse, area);
                    redraw = true;
                }
                Event::Resize(_, _) => redraw = true,
                Event::FocusGained | Event::FocusLost | Event::Paste(_) => {}
            }
        }
        let now = app.instant();
        let next_refresh = app.next_refresh();
        redraw |= refresh_if_due(now, next_refresh, || app.refresh());
    }
}

trait SnapshotLoader {
    fn poll(&mut self) -> Option<Result<Box<data::CapturedSnapshot>, Error>>;
}

impl SnapshotLoader for offline::Loader {
    fn poll(&mut self) -> Option<Result<Box<data::CapturedSnapshot>, Error>> {
        Self::poll(self)
    }
}

trait TerminalApplication {
    fn finish_offline_load(&mut self, snapshot: Box<data::CapturedSnapshot>);
    fn finish_offline_error(&mut self, error: String);
    fn poll_discovery(&mut self) -> bool;
    fn poll_snapshot_capture(&mut self) -> bool;
    fn poll_filter(&mut self) -> bool;
    fn poll_recorder_statistics(&mut self) -> bool;
    fn poll_recording_configuration(&mut self) -> bool;
    fn instant(&self) -> Instant;
    fn next_refresh(&self) -> Instant;
    fn has_animated_status(&self) -> bool;
    fn draw(&mut self, frame: &mut ratatui::Frame<'_>);
    fn should_exit(&mut self, key: crossterm::event::KeyEvent) -> bool;
    fn handle_mouse(&mut self, mouse: crossterm::event::MouseEvent, area: ratatui::layout::Rect);
    fn refresh(&mut self) -> bool;
}

#[expect(
    clippy::use_self,
    reason = "fully qualified calls select App's inherent methods instead of recursively invoking this adapter trait"
)]
impl TerminalApplication for app::App {
    fn finish_offline_load(&mut self, snapshot: Box<data::CapturedSnapshot>) {
        app::App::finish_offline_load(self, snapshot);
    }

    fn finish_offline_error(&mut self, error: String) {
        self.snapshot_error = Some(error);
        self.status = "Snapshot loading failed; F1 explains unavailable data. q/Esc exits.".into();
    }

    fn poll_discovery(&mut self) -> bool {
        app::App::poll_discovery(self)
    }

    fn poll_snapshot_capture(&mut self) -> bool {
        app::App::poll_snapshot_capture(self)
    }

    fn poll_filter(&mut self) -> bool {
        app::App::poll_filter(self)
    }

    fn poll_recorder_statistics(&mut self) -> bool {
        app::App::poll_recorder_statistics(self)
    }

    fn poll_recording_configuration(&mut self) -> bool {
        app::App::poll_recording_configuration(self)
    }

    fn instant(&self) -> Instant {
        self.io.instant()
    }

    fn next_refresh(&self) -> Instant {
        app::App::next_refresh(self)
    }

    fn has_animated_status(&self) -> bool {
        app::App::has_animated_status(self)
    }

    fn draw(&mut self, frame: &mut ratatui::Frame<'_>) {
        app::App::draw(self, frame);
    }

    fn should_exit(&mut self, key: crossterm::event::KeyEvent) -> bool {
        should_exit(self, key)
    }

    fn handle_mouse(&mut self, mouse: crossterm::event::MouseEvent, area: ratatui::layout::Rect) {
        app::App::handle_mouse(self, mouse, area);
    }

    // #[gamma::skip(fn_value.bool_false, tag = "unreachable", reason = "App::refresh returns true only when the operating system refuses to create a worker thread; thread creation failure is not deterministically injectable here.")]
    fn refresh(&mut self) -> bool {
        app::App::refresh(self)
    }
}

trait TerminalRuntime {
    fn draw(&mut self, app: &mut impl TerminalApplication) -> io::Result<()>;
    fn area(&self) -> io::Result<ratatui::layout::Rect>;
    fn poll(&mut self, wait: Duration) -> io::Result<bool>;
    fn read(&mut self) -> io::Result<Event>;
}

struct RuntimeTerminal<B: Backend, G> {
    terminal: Terminal<B>,
    _guard: G,
    poll: fn(Duration) -> io::Result<bool>,
    read: fn() -> io::Result<Event>,
}

type NativeTerminal = RuntimeTerminal<CrosstermBackend<io::Stdout>, TerminalGuard<io::Stdout, fn() -> io::Result<()>>>;

fn terminal_from_backend<B>(backend: B) -> io::Result<Terminal<B>>
where
    B: Backend,
    B::Error: Send + Sync + 'static,
{
    let mut terminal = Terminal::new(backend).map_err(io::Error::other)?;
    terminal.clear().map_err(io::Error::other)?;
    Ok(terminal)
}

impl NativeTerminal {
    #[cfg_attr(coverage_nightly, coverage(off))]
    fn enter() -> Result<Self, Error> {
        let guard = TerminalGuard::enter()?;
        let backend = CrosstermBackend::new(io::stdout());
        terminal_from_backend(backend)
            .map(|terminal| Self {
                terminal,
                _guard: guard,
                poll: event::poll,
                read: event::read,
            })
            .map_err(Error::Io)
    }
}

impl<B, G> TerminalRuntime for RuntimeTerminal<B, G>
where
    B: Backend,
    B::Error: Send + Sync + 'static,
{
    fn draw(&mut self, app: &mut impl TerminalApplication) -> io::Result<()> {
        self.terminal.draw(|frame| app.draw(frame)).map(|_| ()).map_err(io::Error::other)
    }

    fn area(&self) -> io::Result<ratatui::layout::Rect> {
        let size = self.terminal.size().map_err(io::Error::other)?;
        Ok(ratatui::layout::Rect::new(0, 0, size.width, size.height))
    }

    fn poll(&mut self, wait: Duration) -> io::Result<bool> {
        (self.poll)(wait)
    }

    fn read(&mut self) -> io::Result<Event> {
        (self.read)()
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

fn prepare_terminal<I, O>(
    stdin: &I,
    stdout: &O,
    stdin_is_terminal: impl FnOnce(&I) -> bool,
    stdout_is_terminal: impl FnOnce(&O) -> bool,
    enable_raw: impl FnOnce() -> io::Result<()>,
) -> Result<(), Error> {
    let stdin_is_terminal = stdin_is_terminal(stdin);
    let stdout_is_terminal = stdout_is_terminal(stdout);
    if !stdin_is_terminal || !stdout_is_terminal {
        return Err(Error::Io(io::Error::new(
            io::ErrorKind::Unsupported,
            "an interactive terminal is required",
        )));
    }
    enable_raw().map_err(Error::Io)
}

impl TerminalGuard<io::Stdout, fn() -> io::Result<()>> {
    #[cfg_attr(coverage_nightly, coverage(off))]
    fn enter() -> Result<Self, Error> {
        prepare_terminal(
            &io::stdin(),
            &io::stdout(),
            IsTerminal::is_terminal,
            IsTerminal::is_terminal,
            enable_raw_mode,
        )?;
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

impl From<super::control::Error> for Error {
    fn from(error: super::control::Error) -> Self {
        match error {
            super::control::Error::Io(error) => Self::Io(error),
            super::control::Error::Protocol(error) => Self::Protocol(error),
            super::control::Error::Remote(message) => Self::Remote(message),
            super::control::Error::UnexpectedResponse => Self::UnexpectedResponse,
            super::control::Error::RecordingUnconfirmed(error) => Self::from(*error),
            error @ (super::control::Error::ProcessNotFound { .. }
            | super::control::Error::InvalidProcessId
            | super::control::Error::ConfigurationMismatch) => Self::Remote(error.to_string()),
        }
    }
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
            Self::Protocol(error) => Some(error),
            #[cfg(test)]
            Self::MemorySnapshot(error) => Some(error),
            Self::Remote(_) | Self::Clock(_) | Self::UnexpectedResponse | Self::SnapshotFile { .. } => None,
        }
    }
}

#[cfg(test)]
#[path = "mod_tests.rs"]
mod tests;
