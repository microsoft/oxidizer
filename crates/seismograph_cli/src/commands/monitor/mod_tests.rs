// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::error::Error as _;
use std::io;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::backend::{Backend, ClearType, TestBackend, WindowSize};
use ratatui::layout::{Position, Size};

use super::{
    Error, RuntimeTerminal, SnapshotLoad, SnapshotLoader, TerminalApplication, TerminalGuard, TerminalRuntime, app, data, prepare_terminal,
    refresh_if_due, refresh_is_due, run_terminal, should_exit, terminal_from_backend,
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
            self.result.take().or_else(|| {
                Some(Err(Error::snapshot_file(
                    std::path::Path::new("fake-loader.seismograph"),
                    "snapshot loader stopped unexpectedly",
                )))
            })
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
    insta::assert_snapshot!("terminal_adapter_browser", super::test_ui::buffer_text(&terminal));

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
    insta::assert_snapshot!("terminal_adapter_help", super::test_ui::buffer_text(&terminal));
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
    insta::assert_snapshot!("terminal_adapter_help_scrolled", super::test_ui::buffer_text(&terminal));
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
    let path = PathBuf::from("monitor-loader.seismograph");
    let bytes = b"invalid snapshot".to_vec();
    let mut loader = super::offline::Loader::start_reader(
        path.clone(),
        std::io::Cursor::new(bytes.clone()),
        u64::try_from(bytes.len()).unwrap(),
    )
    .unwrap();
    let mut result = None;
    poll_until_complete(|| {
        result = <super::offline::Loader as SnapshotLoader>::poll(&mut loader);
        result.is_some()
    });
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
    let terminal = FakeTerminal::new(Rc::clone(&terminal_state), [crossterm::event::Event::FocusGained, quit()]);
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
    let terminal = FakeTerminal::new(Rc::clone(&terminal_state), [crossterm::event::Event::FocusGained, quit()]);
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
    let protocol = Error::Protocol(seismograph_protocol::read_response(&mut &[][..]).unwrap_err());
    let memory = Error::MemorySnapshot(seismograph_rallocator::decode(b"invalid").unwrap_err());
    assert!(io.source().is_some());
    assert!(protocol.source().is_some());
    assert!(memory.source().is_some());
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
