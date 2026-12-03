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
    let ViewArgs { snapshot_file } = args;
    // Open before entering raw mode so missing files also fail in redirected shells.
    let file = std::fs::File::open(&snapshot_file).map_err(|error| Error::snapshot_file(&snapshot_file, error))?;
    let app = app::App::offline(snapshot_file.clone());
    // #[gamma::skip(try.propagate_to_unwrap, tag = "unreachable", reason = "Loader::start fails only when the operating system refuses to create its worker thread; thread creation failure is not deterministically injectable here.")]
    let loader = offline::Loader::start(snapshot_file, file)?;
    run_terminal(app, SnapshotLoad::Pending(loader), NativeTerminal::enter()?)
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
    use std::cell::{Cell, RefCell};
    use std::collections::VecDeque;
    use std::error::Error as _;
    use std::io;
    use std::path::PathBuf;
    use std::process::{Command, Stdio};
    use std::rc::Rc;
    use std::time::Duration;

    use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    use ratatui::backend::{Backend, ClearType, TestBackend, WindowSize};
    use ratatui::layout::{Position, Size};

    use super::{
        Error, RuntimeTerminal, SnapshotLoad, SnapshotLoader, TerminalApplication, TerminalGuard, TerminalRuntime, app, data,
        prepare_terminal, refresh_if_due, refresh_is_due, run_terminal, should_exit, terminal_from_backend,
    };

    #[derive(Default)]
    struct FakeAppState {
        draws: usize,
        mouse_events: usize,
        loaded: usize,
        load_error: Option<String>,
        refreshes: usize,
    }

    struct FakeApp {
        state: Rc<RefCell<FakeAppState>>,
        polls: [VecDeque<bool>; 5],
        refresh: VecDeque<bool>,
        now: std::time::Instant,
        instants: RefCell<VecDeque<std::time::Instant>>,
        next_refresh: std::time::Instant,
        busy: bool,
        busy_values: RefCell<VecDeque<bool>>,
    }

    impl FakeApp {
        fn new(state: Rc<RefCell<FakeAppState>>) -> Self {
            let now = std::time::Instant::now();
            Self {
                state,
                polls: std::array::from_fn(|_| VecDeque::new()),
                refresh: VecDeque::new(),
                now,
                instants: RefCell::new(VecDeque::new()),
                next_refresh: now + Duration::from_mins(1),
                busy: false,
                busy_values: RefCell::new(VecDeque::new()),
            }
        }

        fn poll_result(&mut self, index: usize) -> bool {
            self.polls[index].pop_front().unwrap_or(false)
        }
    }

    impl TerminalApplication for FakeApp {
        fn finish_offline_load(&mut self, _snapshot: Box<data::CapturedSnapshot>) {
            self.state.borrow_mut().loaded += 1;
        }

        fn finish_offline_error(&mut self, error: String) {
            self.state.borrow_mut().load_error = Some(error);
        }

        fn poll_discovery(&mut self) -> bool {
            self.poll_result(0)
        }

        fn poll_snapshot_capture(&mut self) -> bool {
            self.poll_result(1)
        }

        fn poll_filter(&mut self) -> bool {
            self.poll_result(2)
        }

        fn poll_recorder_statistics(&mut self) -> bool {
            self.poll_result(3)
        }

        fn poll_recording_configuration(&mut self) -> bool {
            self.poll_result(4)
        }

        fn instant(&self) -> std::time::Instant {
            self.instants.borrow_mut().pop_front().unwrap_or(self.now)
        }

        fn next_refresh(&self) -> std::time::Instant {
            self.next_refresh
        }

        fn has_animated_status(&self) -> bool {
            self.busy_values.borrow_mut().pop_front().unwrap_or(self.busy)
        }

        fn draw(&mut self, _frame: &mut ratatui::Frame<'_>) {
            self.state.borrow_mut().draws += 1;
        }

        fn should_exit(&mut self, key: KeyEvent) -> bool {
            key.kind == KeyEventKind::Press && key.code == KeyCode::Char('q')
        }

        fn handle_mouse(&mut self, _mouse: MouseEvent, _area: ratatui::layout::Rect) {
            self.state.borrow_mut().mouse_events += 1;
        }

        fn refresh(&mut self) -> bool {
            self.state.borrow_mut().refreshes += 1;
            self.refresh.pop_front().unwrap_or(false)
        }
    }

    #[derive(Default)]
    struct FakeTerminalState {
        draws: usize,
        area_reads: usize,
        waits: Vec<Duration>,
    }

    struct FakeTerminal {
        state: Rc<RefCell<FakeTerminalState>>,
        events: VecDeque<crossterm::event::Event>,
        failure: FakeTerminalFailure,
    }

    #[derive(Clone, Copy, Default, Eq, PartialEq)]
    enum FakeTerminalFailure {
        #[default]
        None,
        Draw,
        Area,
        Poll,
        Read,
    }

    impl FakeTerminal {
        fn new(state: Rc<RefCell<FakeTerminalState>>, events: impl IntoIterator<Item = crossterm::event::Event>) -> Self {
            Self {
                state,
                events: events.into_iter().collect(),
                failure: FakeTerminalFailure::None,
            }
        }
    }

    impl TerminalRuntime for FakeTerminal {
        fn draw(&mut self, app: &mut impl TerminalApplication) -> io::Result<()> {
            if self.failure == FakeTerminalFailure::Draw {
                return Err(io::Error::other("draw failed"));
            }
            self.state.borrow_mut().draws += 1;
            let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
            terminal.draw(|frame| app.draw(frame)).unwrap();
            Ok(())
        }

        fn area(&self) -> io::Result<ratatui::layout::Rect> {
            if self.failure == FakeTerminalFailure::Area {
                return Err(io::Error::other("area failed"));
            }
            self.state.borrow_mut().area_reads += 1;
            Ok(ratatui::layout::Rect::new(0, 0, 80, 24))
        }

        fn poll(&mut self, wait: Duration) -> io::Result<bool> {
            self.state.borrow_mut().waits.push(wait);
            if self.failure == FakeTerminalFailure::Poll {
                Err(io::Error::other("poll failed"))
            } else {
                Ok(!self.events.is_empty())
            }
        }

        fn read(&mut self) -> io::Result<crossterm::event::Event> {
            if self.failure == FakeTerminalFailure::Read {
                Err(io::Error::other("read failed"))
            } else {
                self.events.pop_front().ok_or_else(|| io::Error::other("no scripted event"))
            }
        }
    }

    struct FakeLoader {
        delay: usize,
        result: Option<Result<Box<data::CapturedSnapshot>, Error>>,
    }

    impl SnapshotLoader for FakeLoader {
        fn poll(&mut self) -> Option<Result<Box<data::CapturedSnapshot>, Error>> {
            if self.delay == 0 {
                self.result.take()
            } else {
                self.delay -= 1;
                None
            }
        }
    }

    #[derive(Debug)]
    struct FailingBackend {
        size_fail_after: Option<usize>,
        size_calls: Cell<usize>,
        clear_error: bool,
    }

    impl Backend for FailingBackend {
        type Error = io::Error;

        fn draw<'a, I>(&mut self, _content: I) -> io::Result<()>
        where
            I: Iterator<Item = (u16, u16, &'a ratatui::buffer::Cell)>,
        {
            Ok(())
        }

        fn hide_cursor(&mut self) -> io::Result<()> {
            Ok(())
        }

        fn show_cursor(&mut self) -> io::Result<()> {
            Ok(())
        }

        fn get_cursor_position(&mut self) -> io::Result<Position> {
            Ok(Position::ORIGIN)
        }

        fn set_cursor_position<P: Into<Position>>(&mut self, _position: P) -> io::Result<()> {
            Ok(())
        }

        fn clear(&mut self) -> io::Result<()> {
            if self.clear_error {
                Err(io::Error::other("clear failed"))
            } else {
                Ok(())
            }
        }

        fn clear_region(&mut self, _clear_type: ClearType) -> io::Result<()> {
            self.clear()
        }

        fn size(&self) -> io::Result<Size> {
            let calls = self.size_calls.get();
            if self.size_fail_after.is_some_and(|limit| calls >= limit) {
                Err(io::Error::other("size failed"))
            } else {
                self.size_calls.set(calls + 1);
                Ok(Size::new(80, 24))
            }
        }

        fn window_size(&mut self) -> io::Result<WindowSize> {
            Ok(WindowSize {
                columns_rows: Size::new(80, 24),
                pixels: Size::default(),
            })
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn failed_poll(_wait: Duration) -> io::Result<bool> {
        Err(io::Error::other("event poll failed"))
    }

    #[expect(clippy::unnecessary_wraps, reason = "matches the fallible terminal event reader function pointer")]
    fn focus_event() -> io::Result<crossterm::event::Event> {
        Ok(crossterm::event::Event::FocusGained)
    }

    fn poll_until_complete(mut poll: impl FnMut() -> bool) {
        for _ in 0..100_000 {
            if poll() {
                return;
            }
            std::thread::yield_now();
        }
        panic!("scripted background worker did not complete");
    }

    fn prepared_snapshot() -> Box<data::CapturedSnapshot> {
        super::snapshot::prepare(seismograph::snapshot::DecodedSnapshot::default()).unwrap()
    }

    fn connected_mock_app() -> app::App {
        let (io, _) = seismograph_protocol::io::MonitorIo::new_mocked();
        let directory = seismograph_protocol::discovery::Directory::current(&io).unwrap();
        let owner = io.current_owner().unwrap();
        let process_id = io.process_id();
        let instance_id = io.instance_id().unwrap();
        let descriptor = seismograph_protocol::monitor::MonitorDescriptor {
            name: "test".into(),
            instance: None,
            process_id,
            instance_id,
            endpoint: seismograph_protocol::monitor::MonitorEndpoint::for_instance(directory.path(), &owner, process_id, instance_id),
            owner,
        };
        let mut app = app::App::with_io(io);
        app.screen = app::Screen::Connected {
            descriptor,
            recording: seismograph_protocol::message::RecordingConfiguration::default(),
            tab: app::MonitorTab::Info,
            snapshot: Some(prepared_snapshot()),
        };
        app
    }

    fn key(code: KeyCode, kind: KeyEventKind) -> crossterm::event::Event {
        crossterm::event::Event::Key(KeyEvent {
            code,
            modifiers: KeyModifiers::NONE,
            kind,
            state: KeyEventState::NONE,
        })
    }

    fn quit() -> crossterm::event::Event {
        key(KeyCode::Char('q'), KeyEventKind::Press)
    }

    #[test]
    fn terminal_application_adapter_loads_and_reports_offline_snapshots() {
        let mut app = app::App::offline("capture.seismograph".into());
        <app::App as TerminalApplication>::finish_offline_load(&mut app, prepared_snapshot());
        assert!(matches!(app.screen, app::Screen::Offline { snapshot: Some(_), .. }));

        <app::App as TerminalApplication>::finish_offline_error(&mut app, "decode failed".into());
        assert_eq!(app.snapshot_error.as_deref(), Some("decode failed"));
        assert_eq!(app.status, "Snapshot loading failed; F1 explains unavailable data. q/Esc exits.");
    }

    #[test]
    fn terminal_application_adapter_polls_each_background_worker() {
        let (io, _) = seismograph_protocol::io::MonitorIo::new_mocked();
        let mut discovery = app::App::with_io(io);
        assert!(!<app::App as TerminalApplication>::refresh(&mut discovery));
        poll_until_complete(|| <app::App as TerminalApplication>::poll_discovery(&mut discovery));
        assert!(discovery.status.contains("Seismograph monitors"));

        let mut snapshot = connected_mock_app();
        assert!(!snapshot.handle_key_with_modifiers(KeyCode::Char('s'), KeyModifiers::NONE));
        let mut changed = false;
        poll_until_complete(|| {
            changed |= <app::App as TerminalApplication>::poll_snapshot_capture(&mut snapshot);
            !<app::App as TerminalApplication>::has_animated_status(&snapshot)
        });
        assert!(changed);
        assert!(!<app::App as TerminalApplication>::has_animated_status(&snapshot));

        let mut recorder = connected_mock_app();
        assert!(!<app::App as TerminalApplication>::refresh(&mut recorder));
        poll_until_complete(|| <app::App as TerminalApplication>::poll_recorder_statistics(&mut recorder));
        assert!(!recorder.status.is_empty());

        let mut recording = connected_mock_app();
        assert!(!recording.handle_key_with_modifiers(KeyCode::Char('c'), KeyModifiers::NONE));
        assert!(!recording.handle_key_with_modifiers(KeyCode::Enter, KeyModifiers::NONE));
        poll_until_complete(|| <app::App as TerminalApplication>::poll_recording_configuration(&mut recording));
        assert!(!recording.status.is_empty());

        let mut filter = app::App::offline("capture.seismograph".into());
        <app::App as TerminalApplication>::finish_offline_load(&mut filter, prepared_snapshot());
        assert!(!filter.handle_key_with_modifiers(KeyCode::Char('F'), KeyModifiers::NONE));
        assert!(!filter.handle_key_with_modifiers(KeyCode::Enter, KeyModifiers::NONE));
        poll_until_complete(|| <app::App as TerminalApplication>::poll_filter(&mut filter));
        assert!(!<app::App as TerminalApplication>::has_animated_status(&filter));
    }

    #[test]
    fn terminal_application_adapter_draws_exits_and_handles_mouse() {
        let mut app = app::App::new();
        let mut terminal = ratatui::Terminal::new(TestBackend::new(80, 12)).unwrap();
        terminal
            .draw(|frame| <app::App as TerminalApplication>::draw(&mut app, frame))
            .unwrap();
        let rendered = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(ratatui::buffer::Cell::symbol)
            .collect::<String>();
        assert!(rendered.contains("Seismograph applications"));

        assert!(!<app::App as TerminalApplication>::should_exit(
            &mut app,
            KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE),
        ));
        assert!(<app::App as TerminalApplication>::should_exit(
            &mut app,
            KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE),
        ));

        assert!(!app.handle_key_with_modifiers(KeyCode::F(1), KeyModifiers::NONE));
        terminal
            .draw(|frame| <app::App as TerminalApplication>::draw(&mut app, frame))
            .unwrap();
        let before = terminal.backend().buffer().clone();
        <app::App as TerminalApplication>::handle_mouse(
            &mut app,
            MouseEvent {
                kind: MouseEventKind::ScrollDown,
                column: 1,
                row: 1,
                modifiers: KeyModifiers::NONE,
            },
            ratatui::layout::Rect::new(0, 0, 80, 12),
        );
        terminal
            .draw(|frame| <app::App as TerminalApplication>::draw(&mut app, frame))
            .unwrap();
        assert_ne!(&before, terminal.backend().buffer());
    }

    #[test]
    fn terminal_application_adapter_reports_animated_status() {
        let mut app = app::App::new();
        assert!(!<app::App as TerminalApplication>::has_animated_status(&app));
        app.filters.mark_running(app.io.instant());
        assert!(<app::App as TerminalApplication>::has_animated_status(&app));
    }

    #[test]
    fn terminal_preparation_requires_both_streams_and_preserves_raw_mode_errors() {
        for (stdin, stdout) in [(false, false), (false, true), (true, false)] {
            let error = prepare_terminal(
                &stdin,
                &stdout,
                |value| *value,
                |value| *value,
                || panic!("redirected streams must not enable raw mode"),
            )
            .unwrap_err();
            assert_eq!(error.to_string(), "an interactive terminal is required");
            assert_eq!(
                error
                    .source()
                    .and_then(|source| source.downcast_ref::<io::Error>())
                    .map(io::Error::kind),
                Some(io::ErrorKind::Unsupported),
            );
        }

        let enabled = Cell::new(false);
        prepare_terminal(
            &true,
            &true,
            |value| *value,
            |value| *value,
            || {
                enabled.set(true);
                Ok(())
            },
        )
        .unwrap();
        assert!(enabled.get());

        let error = prepare_terminal(
            &true,
            &true,
            |value| *value,
            |value| *value,
            || Err(io::Error::other("raw mode failed")),
        )
        .unwrap_err();
        assert_eq!(error.to_string(), "raw mode failed");
    }

    #[test]
    fn native_entry_points_report_redirected_terminal_errors() {
        const CHILD_MODE: &str = "SEISMOGRAPH_MONITOR_NATIVE_ENTRY_CHILD";
        const SNAPSHOT_PATH: &str = "SEISMOGRAPH_MONITOR_NATIVE_ENTRY_SNAPSHOT";
        if std::env::var_os(CHILD_MODE).is_some() {
            assert_eq!(
                super::verb(super::VerbArgs).unwrap_err().to_string(),
                "an interactive terminal is required"
            );
            let path = PathBuf::from(std::env::var_os(SNAPSHOT_PATH).unwrap());
            assert_eq!(
                super::view(super::ViewArgs { snapshot_file: path }).unwrap_err().to_string(),
                "an interactive terminal is required"
            );
            return;
        }

        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!("monitor-view-{}.seismograph", std::process::id()));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"invalid snapshot").unwrap();
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "commands::monitor::tests::native_entry_points_report_redirected_terminal_errors",
            ])
            .env(CHILD_MODE, "1")
            .env(SNAPSHOT_PATH, &path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if std::time::Instant::now() >= deadline {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("redirected native entry point did not return");
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        std::fs::remove_file(path).unwrap();
        assert!(status.success(), "redirected native entry child failed with {status}");
    }

    #[test]
    fn runtime_terminal_forwards_draw_area_poll_and_read() {
        let app_state = Rc::new(RefCell::new(FakeAppState::default()));
        let mut app = FakeApp::new(Rc::clone(&app_state));
        let terminal = terminal_from_backend(TestBackend::new(31, 17)).unwrap();
        let mut runtime = RuntimeTerminal {
            terminal,
            _guard: (),
            poll: failed_poll,
            read: focus_event,
        };

        runtime.draw(&mut app).unwrap();
        assert_eq!(app_state.borrow().draws, 1);
        assert_eq!(runtime.area().unwrap(), ratatui::layout::Rect::new(0, 0, 31, 17));
        assert_eq!(runtime.poll(Duration::from_secs(2)).unwrap_err().to_string(), "event poll failed");
        assert_eq!(runtime.read().unwrap(), crossterm::event::Event::FocusGained);
    }

    #[test]
    fn terminal_construction_preserves_size_and_clear_errors() {
        let error = terminal_from_backend(FailingBackend {
            size_fail_after: Some(0),
            size_calls: Cell::new(0),
            clear_error: false,
        })
        .unwrap_err();
        assert_eq!(error.to_string(), "size failed");

        let error = terminal_from_backend(FailingBackend {
            size_fail_after: None,
            size_calls: Cell::new(0),
            clear_error: true,
        })
        .unwrap_err();
        assert_eq!(error.to_string(), "clear failed");

        let terminal = terminal_from_backend(FailingBackend {
            size_fail_after: Some(1),
            size_calls: Cell::new(0),
            clear_error: false,
        })
        .unwrap();
        let runtime = RuntimeTerminal {
            terminal,
            _guard: (),
            poll: failed_poll,
            read: focus_event,
        };
        assert_eq!(runtime.area().unwrap_err().to_string(), "size failed");
    }

    #[test]
    fn offline_loader_adapter_returns_the_worker_result() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!("monitor-loader-{}.seismograph", std::process::id()));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"invalid snapshot").unwrap();
        let mut loader = super::offline::Loader::start(path.clone(), std::fs::File::open(&path).unwrap()).unwrap();
        let mut result = None;
        poll_until_complete(|| {
            result = <super::offline::Loader as SnapshotLoader>::poll(&mut loader);
            result.is_some()
        });
        std::fs::remove_file(&path).unwrap();

        let error = match result.unwrap() {
            Ok(_) => panic!("invalid snapshot unexpectedly loaded"),
            Err(error) => error.to_string(),
        };
        assert!(error.contains(&path.display().to_string()), "{error}");
        assert!(error.contains("malformed"), "{error}");
    }

    #[test]
    fn terminal_loop_redraws_for_each_background_completion() {
        let app_state = Rc::new(RefCell::new(FakeAppState::default()));
        let terminal_state = Rc::new(RefCell::new(FakeTerminalState::default()));
        let mut app = FakeApp::new(Rc::clone(&app_state));
        for (index, queue) in app.polls.iter_mut().enumerate() {
            queue.extend((0..6).map(|iteration| iteration == index + 1));
        }
        let terminal = FakeTerminal::new(
            Rc::clone(&terminal_state),
            std::iter::repeat_n(crossterm::event::Event::FocusGained, 6).chain([quit()]),
        );

        run_terminal(app, SnapshotLoad::<FakeLoader>::Complete, terminal).unwrap();

        assert_eq!(terminal_state.borrow().draws, 6);
        assert_eq!(app_state.borrow().draws, 6);
    }

    #[test]
    fn terminal_loop_redraws_only_for_events_that_change_visible_state() {
        let app_state = Rc::new(RefCell::new(FakeAppState::default()));
        let terminal_state = Rc::new(RefCell::new(FakeTerminalState::default()));
        let app = FakeApp::new(Rc::clone(&app_state));
        let mouse = crossterm::event::Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 3,
            row: 4,
            modifiers: KeyModifiers::NONE,
        });
        let terminal = FakeTerminal::new(
            Rc::clone(&terminal_state),
            [
                crossterm::event::Event::FocusGained,
                crossterm::event::Event::Resize(100, 40),
                key(KeyCode::Char('x'), KeyEventKind::Release),
                mouse,
                quit(),
            ],
        );

        run_terminal(app, SnapshotLoad::<FakeLoader>::Complete, terminal).unwrap();

        assert_eq!(terminal_state.borrow().draws, 3);
        assert_eq!(terminal_state.borrow().area_reads, 1);
        assert_eq!(app_state.borrow().mouse_events, 1);
    }

    #[test]
    fn due_refresh_requests_a_redraw_but_idle_refresh_does_not() {
        let app_state = Rc::new(RefCell::new(FakeAppState::default()));
        let terminal_state = Rc::new(RefCell::new(FakeTerminalState::default()));
        let mut app = FakeApp::new(Rc::clone(&app_state));
        app.next_refresh = app.now;
        app.refresh.extend([false, true, false]);
        let terminal = FakeTerminal::new(Rc::clone(&terminal_state), [crossterm::event::Event::FocusGained, quit()]);

        run_terminal(app, SnapshotLoad::<FakeLoader>::Complete, terminal).unwrap();

        assert_eq!(terminal_state.borrow().draws, 2);
        assert_eq!(app_state.borrow().refreshes, 2);
    }

    #[test]
    fn snapshot_loader_success_and_failure_update_the_app_before_exit() {
        let snapshot = super::snapshot::prepare(seismograph::snapshot::DecodedSnapshot::default()).unwrap();
        let app_state = Rc::new(RefCell::new(FakeAppState::default()));
        let terminal_state = Rc::new(RefCell::new(FakeTerminalState::default()));
        let app = FakeApp::new(Rc::clone(&app_state));
        let terminal = FakeTerminal::new(Rc::clone(&terminal_state), [quit()]);
        run_terminal(
            app,
            SnapshotLoad::Pending(FakeLoader {
                delay: 0,
                result: Some(Ok(snapshot)),
            }),
            terminal,
        )
        .unwrap();
        assert_eq!(app_state.borrow().loaded, 1);

        let app_state = Rc::new(RefCell::new(FakeAppState::default()));
        let terminal_state = Rc::new(RefCell::new(FakeTerminalState::default()));
        let app = FakeApp::new(Rc::clone(&app_state));
        let terminal = FakeTerminal::new(Rc::clone(&terminal_state), [quit()]);
        let error = run_terminal(
            app,
            SnapshotLoad::Pending(FakeLoader {
                delay: 0,
                result: Some(Err(Error::snapshot_file(
                    std::path::Path::new("broken.seismograph"),
                    "decode failed",
                ))),
            }),
            terminal,
        )
        .unwrap_err();
        assert!(error.to_string().contains("broken.seismograph"));
        assert!(app_state.borrow().load_error.as_deref().unwrap().contains("decode failed"));
    }

    #[test]
    fn delayed_snapshot_completion_requests_an_additional_redraw() {
        let snapshot = super::snapshot::prepare(seismograph::snapshot::DecodedSnapshot::default()).unwrap();
        let app_state = Rc::new(RefCell::new(FakeAppState::default()));
        let terminal_state = Rc::new(RefCell::new(FakeTerminalState::default()));
        let app = FakeApp::new(Rc::clone(&app_state));
        let terminal = FakeTerminal::new(Rc::clone(&terminal_state), [crossterm::event::Event::FocusGained, quit()]);

        run_terminal(
            app,
            SnapshotLoad::Pending(FakeLoader {
                delay: 1,
                result: Some(Ok(snapshot)),
            }),
            terminal,
        )
        .unwrap();

        assert_eq!(app_state.borrow().loaded, 1);
        assert_eq!(terminal_state.borrow().draws, 2);
    }

    #[test]
    fn busy_redraw_waits_for_and_fires_at_its_deadline() {
        let app_state = Rc::new(RefCell::new(FakeAppState::default()));
        let terminal_state = Rc::new(RefCell::new(FakeTerminalState::default()));
        let mut app = FakeApp::new(app_state);
        app.busy = true;
        let start = app.now;
        app.instants.borrow_mut().extend([
            start,
            start,
            start,
            start,
            start + super::BUSY_REDRAW_INTERVAL,
            start + super::BUSY_REDRAW_INTERVAL,
        ]);
        let terminal = FakeTerminal::new(Rc::clone(&terminal_state), [crossterm::event::Event::FocusGained, quit()]);

        run_terminal(app, SnapshotLoad::<FakeLoader>::Complete, terminal).unwrap();

        assert_eq!(terminal_state.borrow().draws, 2);
    }

    #[test]
    fn busy_redraw_does_not_run_before_its_deadline() {
        let app_state = Rc::new(RefCell::new(FakeAppState::default()));
        let terminal_state = Rc::new(RefCell::new(FakeTerminalState::default()));
        let mut app = FakeApp::new(app_state);
        app.busy = true;
        let terminal = FakeTerminal::new(
            Rc::clone(&terminal_state),
            [crossterm::event::Event::FocusGained, crossterm::event::Event::FocusGained, quit()],
        );

        run_terminal(app, SnapshotLoad::<FakeLoader>::Complete, terminal).unwrap();

        assert_eq!(terminal_state.borrow().draws, 1);
    }

    #[test]
    fn idle_interval_resets_a_future_busy_redraw_deadline() {
        let app_state = Rc::new(RefCell::new(FakeAppState::default()));
        let terminal_state = Rc::new(RefCell::new(FakeTerminalState::default()));
        let app = FakeApp::new(app_state);
        app.busy_values.borrow_mut().extend([true, false, true]);
        let terminal = FakeTerminal::new(
            Rc::clone(&terminal_state),
            [crossterm::event::Event::FocusGained, crossterm::event::Event::FocusGained, quit()],
        );

        run_terminal(app, SnapshotLoad::<FakeLoader>::Complete, terminal).unwrap();

        assert_eq!(terminal_state.borrow().draws, 2);
    }

    #[test]
    fn busy_wait_uses_the_earlier_animation_deadline() {
        let app_state = Rc::new(RefCell::new(FakeAppState::default()));
        let terminal_state = Rc::new(RefCell::new(FakeTerminalState::default()));
        let mut app = FakeApp::new(app_state);
        app.busy = true;
        let start = app.now;
        app.instants.borrow_mut().extend([start, start, start + Duration::from_millis(95)]);
        let terminal = FakeTerminal::new(Rc::clone(&terminal_state), [quit()]);

        run_terminal(app, SnapshotLoad::<FakeLoader>::Complete, terminal).unwrap();

        assert_eq!(terminal_state.borrow().waits, [Duration::from_millis(5)]);
    }

    #[test]
    fn pressed_non_exit_key_requests_the_next_redraw() {
        let app_state = Rc::new(RefCell::new(FakeAppState::default()));
        let terminal_state = Rc::new(RefCell::new(FakeTerminalState::default()));
        let app = FakeApp::new(app_state);
        let terminal = FakeTerminal::new(Rc::clone(&terminal_state), [key(KeyCode::Char('x'), KeyEventKind::Press), quit()]);

        run_terminal(app, SnapshotLoad::<FakeLoader>::Complete, terminal).unwrap();

        assert_eq!(terminal_state.borrow().draws, 2);
    }

    #[test]
    fn terminal_loop_propagates_draw_poll_and_read_errors() {
        for failure in ["draw", "area", "poll", "read"] {
            let app_state = Rc::new(RefCell::new(FakeAppState::default()));
            let terminal_state = Rc::new(RefCell::new(FakeTerminalState::default()));
            let app = FakeApp::new(app_state);
            let events = if failure == "area" {
                vec![
                    crossterm::event::Event::Mouse(MouseEvent {
                        kind: MouseEventKind::Down(MouseButton::Left),
                        column: 0,
                        row: 0,
                        modifiers: KeyModifiers::NONE,
                    }),
                    quit(),
                ]
            } else {
                vec![crossterm::event::Event::FocusGained, quit()]
            };
            let mut terminal = FakeTerminal::new(terminal_state, events);
            terminal.failure = match failure {
                "draw" => FakeTerminalFailure::Draw,
                "area" => FakeTerminalFailure::Area,
                "poll" => FakeTerminalFailure::Poll,
                "read" => FakeTerminalFailure::Read,
                _ => unreachable!(),
            };

            let error = run_terminal(app, SnapshotLoad::<FakeLoader>::Complete, terminal).unwrap_err();
            assert!(error.to_string().contains(failure), "{failure}: {error}");
        }
    }

    #[test]
    fn terminal_loop_caps_idle_waits_at_the_background_poll_interval() {
        let app_state = Rc::new(RefCell::new(FakeAppState::default()));
        let terminal_state = Rc::new(RefCell::new(FakeTerminalState::default()));
        let app = FakeApp::new(app_state);
        let terminal = FakeTerminal::new(Rc::clone(&terminal_state), [quit()]);

        run_terminal(app, SnapshotLoad::<FakeLoader>::Complete, terminal).unwrap();

        assert_eq!(terminal_state.borrow().waits, [super::BACKGROUND_POLL_INTERVAL]);
    }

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
                event(KeyCode::Char('x'), KeyModifiers::CONTROL, KeyEventKind::Press),
                event(KeyCode::Char('c'), KeyModifiers::NONE, KeyEventKind::Press),
                event(KeyCode::Char('q'), KeyModifiers::NONE, KeyEventKind::Release),
            ]
            .map(|key| should_exit(&mut app::App::new(), key)),
            [true, true, false, false, false]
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

        assert!(!<app::App as TerminalApplication>::poll_discovery(&mut app));
        assert!(!<app::App as TerminalApplication>::poll_snapshot_capture(&mut app));
        assert!(!<app::App as TerminalApplication>::poll_filter(&mut app));
        assert!(!<app::App as TerminalApplication>::poll_recorder_statistics(&mut app));
        assert!(!<app::App as TerminalApplication>::poll_recording_configuration(&mut app));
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
