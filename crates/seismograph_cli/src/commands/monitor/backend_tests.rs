// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Consumer-boundary tests for backend state, filtering, and monitor navigation.

use crossterm::event::KeyCode;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::style::Color;
use seismograph::snapshot::SourceSnapshot;

use super::app::{AllocatorBackend, App, MonitorTab, Screen};
use super::data::CapturedSnapshot;
use super::filter::{FilterSpec, RuntimeStackMode};
use super::mimalloc_ui::Depth;
use super::mouse::ListTarget;
use crate::mimalloc_view::fixture;

fn capture(sources: &[SourceSnapshot]) -> Box<CapturedSnapshot> {
    let bytes = fixture::container(sources);
    super::snapshot::prepare(seismograph::snapshot::decode(&bytes).unwrap()).unwrap()
}

fn app(sources: &[SourceSnapshot]) -> App {
    let mut app = App::offline("backend-fixture.seismograph".into());
    app.finish_offline_load(capture(sources));
    if let Screen::Offline { tab, .. } = &mut app.screen {
        *tab = MonitorTab::Heaps;
    }
    app
}

fn draw_terminal(app: &App, width: u16, height: u16) -> Terminal<TestBackend> {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| app.draw_with_test_version(frame, "98.76.54")).unwrap();
    terminal
}

fn render(app: &App, width: u16, height: u16) -> String {
    super::test_ui::buffer_text(&draw_terminal(app, width, height))
}

fn lazy_capture() -> Box<CapturedSnapshot> {
    use seismograph::recorder::event::{Address, Event, EventKind, EventPayload, EventSequence, EventTimestamp, Events, ObjectId};
    use seismograph::recorder::thread::ThreadId;
    use seismograph::snapshot::{DecodedSnapshot, Symbol};

    super::snapshot::prepare({
        let mut value = DecodedSnapshot::new();
        value.events = {
            let mut value = Events::new();
            value.total_events = 9;
            value.lost_events = 6;
            value.events = [EventKind::ArcClone, EventKind::MutexAccess, EventKind::CacheHit]
                .into_iter()
                .enumerate()
                .map(|(index, kind)| {
                    Event::new(
                        ThreadId::new(1),
                        EventSequence::new(index as u64 + 1),
                        kind,
                        EventPayload::Object(ObjectId::new(index as u64 + 1)),
                    )
                    .timestamp(EventTimestamp::from_ticks(index as u64 + 1))
                    .call_stack(vec![Address::new(if index == 1 { 2 } else { 1 })])
                })
                .collect();
            value
        };
        value.symbols = [(1, "app::work"), (2, "noise::work")]
            .map(|(address, name)| {
                let mut value = Symbol::new(Address::new(address));
                value.name = Some(name.into());
                value
            })
            .into();
        value
    })
    .unwrap()
}

// These private states prove that hidden analyses did not run, without timing
// thresholds or adding inspection APIs to the CLI.
fn analyses(capture: &CapturedSnapshot) -> [bool; 6] {
    [
        capture.test.allocations.get().is_some(),
        capture.test.primitives.get().is_some(),
        capture.test.io.get().is_some(),
        capture.test.cache.get().is_some(),
        capture.test.threads.get().is_some(),
        capture.hotspots.get().is_some(),
    ]
}

fn loaded(app: &App) -> &CapturedSnapshot {
    let Screen::Offline {
        snapshot: Some(capture), ..
    } = &app.screen
    else {
        panic!("fixture must contain an offline capture");
    };
    capture
}

#[test]
fn preparation_and_info_leave_legacy_analyses_uninitialized() {
    let capture = lazy_capture();
    assert_eq!(analyses(&capture), [false; 6]);
    let mut app = App::offline("lazy.seismograph".into());
    app.finish_offline_load(capture);
    assert_eq!(analyses(loaded(&app)), [false; 6]);
    let info = render(&app, 180, 60);
    insta::assert_snapshot!("backend_lazy_info", info);
    assert_eq!(analyses(loaded(&app)), [false; 6]);

    app.handle_key(KeyCode::Char('9'));
    insta::assert_snapshot!("backend_lazy_cache", render(&app, 180, 60));
    assert_eq!(analyses(loaded(&app)), [false; 6]);
    assert_eq!(loaded(&app).model().cache().tiers().len(), 1);
    insta::assert_snapshot!("backend_lazy_cache", render(&app, 180, 60));
    assert_eq!(analyses(loaded(&app)), [false; 6]);
}

#[test]
fn visible_views_initialize_only_their_own_analysis_and_reuse_it_on_redraw() {
    for (key, slots, snapshot) in [
        ('3', &[][..], "backend_lazy_allocations"),
        ('4', &[][..], "backend_lazy_primitives"),
        ('5', &[][..], "backend_lazy_threads"),
        ('6', &[][..], "backend_lazy_runtime"),
        ('8', &[][..], "backend_lazy_io"),
        ('0', &[5][..], "backend_lazy_hotspots"),
    ] {
        let mut app = App::offline("lazy.seismograph".into());
        app.finish_offline_load(lazy_capture());
        render(&app, 180, 60);
        app.handle_key(KeyCode::Char(key));
        insta::assert_snapshot!(snapshot, render(&app, 180, 60));
        let mut expected = [false; 6];
        for &slot in slots {
            expected[slot] = true;
        }
        assert_eq!(analyses(loaded(&app)), expected, "{key}");
        if key == '6' {
            assert_eq!(super::runtime_model_ui::runtime_count(loaded(&app)), 0);
        }
        if key == '5' {
            assert_ne!(super::thread_ui::total(loaded(&app), super::app::ThreadFocus::Threads), 0);
        }
        if key == '3' {
            assert_eq!(super::allocation_ui::total(loaded(&app), false), 0);
        }
        insta::assert_snapshot!(snapshot, render(&app, 180, 60));
        assert_eq!(analyses(loaded(&app)), expected, "{key}");
    }
}

#[test]
fn filters_and_new_captures_get_independent_views_and_demand_caches() {
    let original = lazy_capture();
    assert_eq!(original.primitives().groups.len(), 2);
    let index = original.filter_index.as_ref().unwrap();
    let app_filter = FilterSpec::parse("crate:app", "", false, RuntimeStackMode::Event).unwrap();
    let noise_filter = FilterSpec::parse("crate:noise", "", false, RuntimeStackMode::Event).unwrap();
    let filtered = index.render(&app_filter);
    assert_eq!(analyses(&filtered), [false; 6]);
    assert_eq!(
        filtered
            .model()
            .capture()
            .events()
            .iter()
            .map(|event| event.id().get())
            .collect::<Vec<_>>(),
        [0, 2],
    );
    let mut app = App::offline("filtered.seismograph".into());
    app.finish_offline_load(filtered);
    render(&app, 180, 60);
    app.handle_key(KeyCode::Char('9'));
    insta::assert_snapshot!("backend_filtered_cache", render(&app, 180, 60));
    assert_eq!(analyses(loaded(&app)), [false; 6]);
    app.handle_key(KeyCode::Char('4'));
    insta::assert_snapshot!("backend_filtered_primitives", render(&app, 180, 60));
    assert_eq!(analyses(loaded(&app)), [false; 6]);
    assert_eq!(loaded(&app).model().primitives().families().len(), 1);
    let primitives = std::ptr::from_ref(loaded(&app).primitives());
    assert_eq!(loaded(&app).primitives().groups.len(), 1);
    insta::assert_snapshot!("backend_filtered_primitives", render(&app, 180, 60));
    assert_eq!(std::ptr::from_ref(loaded(&app).primitives()), primitives);

    let other = index.render(&noise_filter);
    assert_eq!(analyses(&other), [false; 6]);
    assert_eq!(
        other
            .model()
            .capture()
            .events()
            .iter()
            .map(|event| event.id().get())
            .collect::<Vec<_>>(),
        [1],
    );
    assert_eq!(other.primitives().groups.len(), 1);
    assert_eq!(other.primitives().groups[0].kind, super::data::PrimitiveKind::Mutex);
    assert_eq!(original.primitives().groups.len(), 2);

    app.finish_offline_load(lazy_capture());
    assert_eq!(analyses(loaded(&app)), [false; 6]);
    assert!(!std::sync::Arc::ptr_eq(loaded(&app).filter_index.as_ref().unwrap(), index));
}

#[test]
fn filtering_real_container_events_preserves_both_original_typed_backend_snapshots() {
    let native = crate::native_view::fixture::snapshot();
    let mimalloc = fixture::snapshot();
    let original = capture(&[fixture::source(&native.clone().into()), fixture::source(&mimalloc)]);
    let index = original.filter_index.as_ref().unwrap();
    let filter = FilterSpec::parse("crate:not_captured", "", false, RuntimeStackMode::Event).unwrap();

    let filtered = index.render(&filter);

    assert_eq!(
        (
            filtered.test.native.as_deref(),
            filtered.test.mimalloc.as_deref(),
            filtered.model().selection().events.reported,
            filtered.model().selection().events.selected,
            filtered.heap_error.as_deref(),
        ),
        (Some(&native), Some(&mimalloc), 1, 0, None),
    );
    assert!(std::sync::Arc::ptr_eq(
        original.test.mimalloc.as_ref().unwrap(),
        filtered.test.mimalloc.as_ref().unwrap()
    ));
}

#[test]
fn source_backend_mismatch_stops_monitor_snapshot_preparation() {
    let mut source = fixture::source(&fixture::snapshot());
    source.id = seismograph_rallocator::source::ID;
    let decoded = seismograph::snapshot::decode(&fixture::container(&[source])).unwrap();

    let error = super::snapshot::prepare(decoded).err().unwrap();

    assert_eq!(error, "native allocator source contains a mimalloc allocator payload");
}

#[test]
fn duplicate_mimalloc_sources_stop_monitor_preparation_instead_of_replacing_state() {
    let source = fixture::source(&fixture::snapshot());
    let mut decoded = seismograph::snapshot::decode(&fixture::container(std::slice::from_ref(&source))).unwrap();
    decoded.sources.push(source);

    let error = super::snapshot::prepare(decoded).err().unwrap();

    assert_eq!(error, "multiple mimalloc sources make the inventory ambiguous");
}

#[test]
fn filtered_mimalloc_capture_renders_the_same_global_measurements() {
    let capture = capture(&[fixture::source(&fixture::snapshot())]);
    let filtered = capture
        .filter_index
        .as_ref()
        .unwrap()
        .render(&FilterSpec::parse("crate:not_captured", "", false, RuntimeStackMode::Event).unwrap());
    let mut app = App::offline("filtered-backend.seismograph".into());
    app.finish_offline_load(filtered);
    if let Screen::Offline { tab, .. } = &mut app.screen {
        *tab = MonitorTab::Heaps;
    }

    insta::assert_snapshot!("backend_mimalloc_filtered_global", render(&app, 180, 60));
}

#[test]
fn indexed_abandoned_zeroes_preserve_unknown_coverage_for_huge_singleton_and_os_pages() {
    let mut payload = fixture::snapshot();
    let seismograph_rallocator::snapshot::BackendState::Mimalloc(state) = &mut payload.backend else {
        unreachable!();
    };
    state.global.abandoned_pages.fill(0);
    let mut app = app(&[fixture::source(&payload)]);
    render(&app, 180, 60);
    app.handle_key(KeyCode::Enter);
    app.handle_key(KeyCode::End);

    insta::assert_snapshot!("backend_mimalloc_indexed_zero_abandoned_detail", render(&app, 180, 60));
}

#[test]
fn mimalloc_explorer_navigates_global_owners_classes_and_help() {
    let mut app = app(&[fixture::source(&fixture::snapshot())]);
    render(&app, 180, 60);

    app.handle_key(KeyCode::Enter);
    insta::assert_snapshot!("backend_mimalloc_narrow_global_detail", render(&app, 70, 32));
    assert!(!app.handle_key(KeyCode::Esc));

    for key in [KeyCode::Down, KeyCode::Enter, KeyCode::F(1)] {
        assert!(!app.handle_key(key));
    }
    insta::assert_snapshot!("backend_mimalloc_classes_help", render(&app, 180, 60));
    assert!(!app.handle_key(KeyCode::Esc));

    for key in [KeyCode::End, KeyCode::Enter] {
        assert!(!app.handle_key(key));
    }
    assert_eq!(app.heap_view.mimalloc.depth, Depth::Detail);
    insta::assert_snapshot!("backend_mimalloc_class_73_detail", render(&app, 180, 60));

    for key in [KeyCode::Backspace, KeyCode::Esc] {
        assert!(!app.handle_key(key));
    }
    assert_eq!(app.heap_view.mimalloc.depth, Depth::Root);
    assert!(matches!(app.screen, Screen::Offline { snapshot: Some(_), .. }));
    let terminal = draw_terminal(&app, 180, 60);
    let buffer = terminal.backend().buffer();
    let border_colors = (0..180)
        .filter(|x| buffer[(*x, 9)].symbol() == "┌")
        .map(|x| buffer[(x, 9)].style().fg)
        .collect::<Vec<_>>();
    assert_eq!(border_colors, [Some(Color::Cyan), Some(Color::DarkGray), Some(Color::DarkGray)]);

    for key in [KeyCode::Down, KeyCode::Enter, KeyCode::Enter] {
        assert!(!app.handle_key(key));
    }
    insta::assert_snapshot!("backend_mimalloc_unobserved_heap_detail", render(&app, 180, 60));

    app.activate_mouse_row(ListTarget::HeapBuckets, 6);
    app.handle_key(KeyCode::Enter);
    app.activate_mouse_row(ListTarget::NativeClasses, 1);
    app.handle_key(KeyCode::Enter);
    insta::assert_snapshot!("backend_mimalloc_exited_heap_detail", render(&app, 180, 60));
}

#[test]
fn class_details_scroll_to_actual_wrapped_bounds_and_survive_resize() {
    let mut app = app(&[fixture::source(&fixture::snapshot())]);
    for key in [KeyCode::Down, KeyCode::Enter, KeyCode::Down, KeyCode::Enter] {
        app.handle_key(key);
    }
    render(&app, 80, 24);
    app.handle_key(KeyCode::End);
    let bottom = render(&app, 80, 24);
    let limit = app.panels.rows.native_scroll_limit.get();
    assert!(limit > 5);
    insta::assert_snapshot!("backend_mimalloc_class_detail_scrolled_bottom", bottom);
    app.handle_key(KeyCode::PageUp);
    insta::assert_snapshot!("backend_mimalloc_class_detail_scrolled_page_up", render(&app, 80, 24));
    assert_eq!(app.heap_view.mimalloc.scroll, limit - 5);
    app.handle_key(KeyCode::End);
    render(&app, 80, 32);
    let resized_limit = app.panels.rows.native_scroll_limit.get();
    app.handle_key(KeyCode::Up);
    assert_eq!(app.heap_view.mimalloc.scroll, resized_limit.saturating_sub(1));
    app.handle_key(KeyCode::Home);
    insta::assert_snapshot!("backend_mimalloc_class_detail_scrolled_top", render(&app, 80, 32));
}

#[test]
fn backend_switching_keeps_both_explorers_and_their_independent_selections() {
    let mut app = app(&[
        fixture::source(&crate::native_view::fixture::snapshot().into()),
        fixture::source(&fixture::snapshot()),
    ]);
    render(&app, 180, 60);
    app.handle_key(KeyCode::Down);
    app.handle_key(KeyCode::Down);
    app.handle_key(KeyCode::Enter);
    let native_selection = app.heap_view.native;
    app.handle_key(KeyCode::Char('b'));
    for key in [KeyCode::Down, KeyCode::Enter, KeyCode::End, KeyCode::Enter] {
        app.handle_key(key);
    }
    let mimalloc_selection = app.heap_view.mimalloc;
    insta::assert_snapshot!("backend_switch_mimalloc", render(&app, 180, 60));
    app.handle_key(KeyCode::Char('b'));
    insta::assert_snapshot!("backend_switch_snmalloc", render(&app, 180, 60));
    app.handle_key(KeyCode::Char('b'));
    insta::assert_snapshot!("backend_switch_mimalloc", render(&app, 180, 60));

    assert_eq!(
        (app.heap_view.backend, app.heap_view.native, app.heap_view.mimalloc),
        (AllocatorBackend::Mimalloc, native_selection, mimalloc_selection),
    );
}

#[test]
fn snmalloc_capture_replaces_a_remembered_mimalloc_backend_selection() {
    let mut app = app(&[fixture::source(&fixture::snapshot())]);
    assert_eq!(app.heap_view.backend, AllocatorBackend::Mimalloc);
    let native = fixture::source(&crate::native_view::fixture::snapshot().into());

    app.finish_offline_load(capture(&[native]));

    assert_eq!(app.heap_view.backend, AllocatorBackend::Snmalloc);
}
