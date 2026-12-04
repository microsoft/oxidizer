// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Consumer-boundary tests for backend state, filtering, and monitor navigation.

use crossterm::event::KeyCode;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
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

fn render(app: &App, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| app.draw(frame)).unwrap();
    terminal
        .backend()
        .buffer()
        .content
        .chunks(usize::from(width))
        .map(|row| row.iter().map(ratatui::buffer::Cell::symbol).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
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
    assert!(info.contains("9 accepted · 6 overwritten · 1 threads"), "{info}");
    assert_eq!(analyses(loaded(&app)), [false; 6]);

    app.handle_key(KeyCode::Char('9'));
    let cache = render(&app, 180, 60);
    assert!(cache.contains("1 retained cache events"), "{cache}");
    assert!(cache.contains("9 accepted, 6 overwritten"), "{cache}");
    assert_eq!(analyses(loaded(&app)), [false; 6]);
    assert_eq!(loaded(&app).model().cache().tiers().len(), 1);
    assert_eq!(render(&app, 180, 60), cache);
    assert_eq!(analyses(loaded(&app)), [false; 6]);
}

#[test]
fn visible_views_initialize_only_their_own_analysis_and_reuse_it_on_redraw() {
    for (key, slots, text) in [
        ('3', &[][..], "Allocations"),
        ('4', &[][..], "Arc"),
        ('5', &[][..], "Threads"),
        ('6', &[][..], "Runtime"),
        ('8', &[][..], "I/O"),
        ('0', &[5][..], "Hotspots"),
    ] {
        let mut app = App::offline("lazy.seismograph".into());
        app.finish_offline_load(lazy_capture());
        app.handle_key(KeyCode::Char(key));
        let first = render(&app, 180, 60);
        assert!(first.contains(text), "{key}: {first}");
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
        assert_eq!(render(&app, 180, 60), first, "{key}");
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
    app.handle_key(KeyCode::Char('9'));
    assert!(render(&app, 180, 60).contains("1 retained cache events"));
    assert_eq!(analyses(loaded(&app)), [false; 6]);
    app.handle_key(KeyCode::Char('4'));
    let first = render(&app, 180, 60);
    assert!(first.contains("Arc"));
    assert_eq!(analyses(loaded(&app)), [false; 6]);
    assert_eq!(loaded(&app).model().primitives().families().len(), 1);
    let primitives = std::ptr::from_ref(loaded(&app).primitives());
    assert_eq!(loaded(&app).primitives().groups.len(), 1);
    assert_eq!(render(&app, 180, 60), first);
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

    let text = render(&app, 180, 60);

    for expected in [
        "Mimalloc",
        "OS reservation: 10240 B",
        "Arena bitmap commitment: 4096 B",
        "Direct OS data committed: 1024 B",
        "Total OS commitment: UNKNOWN",
        "class 60: 2 INDEXED regular abandoned pages",
    ] {
        assert!(text.contains(expected), "missing {expected}\n{text}");
    }
    assert!(!text.contains("Native allocator source unavailable"));
}

#[test]
fn indexed_abandoned_zeroes_preserve_unknown_coverage_for_huge_singleton_and_os_pages() {
    let mut payload = fixture::snapshot();
    let seismograph_rallocator::snapshot::BackendState::Mimalloc(state) = &mut payload.backend else {
        unreachable!();
    };
    state.global.abandoned_pages.fill(0);
    let mut app = app(&[fixture::source(&payload)]);
    app.handle_key(KeyCode::Enter);
    app.handle_key(KeyCode::End);

    let text = render(&app, 180, 60);

    for expected in [
        "INDEXED regular abandoned pages by class (bins 0..60",
        "All INDEXED regular abandoned-page counts (bins 0..60) are zero",
        "Unindexed abandoned pages: UNKNOWN (huge/singleton pages and some OS-backed pages)",
        "Zeros do not prove their absence.",
    ] {
        assert!(text.contains(expected), "missing {expected}\n{text}");
    }
    assert!(!text.contains("All abandoned-index counts are zero"));
}

#[test]
fn narrow_global_details_expose_the_full_header_instead_of_only_clipped_summary_rows() {
    let mut app = app(&[fixture::source(&fixture::snapshot())]);
    app.handle_key(KeyCode::Enter);

    let text = render(&app, 70, 32);

    for expected in ["publication", "\n│enabled ", "capture 100 ns", "session 7", "round 5"] {
        assert!(text.contains(expected), "missing {expected}\n{text}");
    }
}

#[test]
fn keyboard_reaches_all_mimalloc_bins_and_returns_to_the_capture_root() {
    let mut app = app(&[fixture::source(&fixture::snapshot())]);
    for key in [KeyCode::Down, KeyCode::Enter, KeyCode::End, KeyCode::Enter] {
        assert!(!app.handle_key(key));
    }
    let details = render(&app, 180, 60);
    assert_eq!(
        (
            app.heap_view.mimalloc.selected_owner,
            app.heap_view.mimalloc.class,
            app.heap_view.mimalloc.depth
        ),
        (Some(11), 73, Depth::Detail),
    );
    assert!(details.contains("Heap #11") && details.contains("Class 73") && details.contains("Initialized capacity blocks: 2"));
    for key in [KeyCode::Backspace, KeyCode::Esc] {
        assert!(!app.handle_key(key));
    }
    assert_eq!(app.heap_view.mimalloc.depth, Depth::Root);
    assert!(matches!(app.screen, Screen::Offline { snapshot: Some(_), .. }));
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
    assert!(limit > 5 && bottom.contains("Retired pages: 1"));
    app.handle_key(KeyCode::PageUp);
    assert_ne!(render(&app, 80, 24), bottom);
    assert_eq!(app.heap_view.mimalloc.scroll, limit - 5);
    app.handle_key(KeyCode::End);
    render(&app, 80, 32);
    let resized_limit = app.panels.rows.native_scroll_limit.get();
    app.handle_key(KeyCode::Up);
    assert_eq!(app.heap_view.mimalloc.scroll, resized_limit.saturating_sub(1));
    app.handle_key(KeyCode::Home);
    let top = render(&app, 80, 32);
    assert!(top.contains("Heap #11") && top.contains("Page walk: PARTIAL"));
}

#[test]
fn unknown_heap_class_details_never_invent_measured_zeroes() {
    let mut app = app(&[fixture::source(&fixture::snapshot())]);
    for key in [KeyCode::Down, KeyCode::Down, KeyCode::Enter, KeyCode::Enter] {
        app.handle_key(key);
    }

    let text = render(&app, 180, 60);

    assert!(text.contains("Heap #12") && text.contains("UNOBSERVED") && text.contains("UNKNOWN, not zero"));
    assert!(!text.contains("Used blocks:") && !text.contains("Initialized capacity blocks:"));
}

#[test]
fn exited_heaps_show_historical_copies_and_never_a_current_lease() {
    let mut app = app(&[fixture::source(&fixture::snapshot())]);
    app.activate_mouse_row(ListTarget::HeapBuckets, 6);
    app.handle_key(KeyCode::Enter);
    app.activate_mouse_row(ListTarget::NativeClasses, 1);
    app.handle_key(KeyCode::Enter);

    let text = render(&app, 180, 60);

    assert!(text.contains("Heap #16") && text.contains("EXITED / historical observation") && text.contains("Used blocks: 40"));
    assert!(!text.contains("stale lease") && !text.contains("current lease"));
}

#[test]
fn backend_switching_keeps_both_explorers_and_their_independent_selections() {
    let mut app = app(&[
        fixture::source(&crate::native_view::fixture::snapshot().into()),
        fixture::source(&fixture::snapshot()),
    ]);
    app.handle_key(KeyCode::Down);
    app.handle_key(KeyCode::Down);
    app.handle_key(KeyCode::Enter);
    let native_selection = app.heap_view.native;
    app.handle_key(KeyCode::Char('b'));
    for key in [KeyCode::Down, KeyCode::Enter, KeyCode::End, KeyCode::Enter] {
        app.handle_key(key);
    }
    let mimalloc_selection = app.heap_view.mimalloc;
    let mimalloc_text = render(&app, 180, 60);
    assert!(mimalloc_text.contains("Backend: mimalloc") && mimalloc_text.contains("Heap #11"));
    app.handle_key(KeyCode::Char('b'));
    let native_text = render(&app, 180, 60);
    assert!(native_text.contains("Backend: snmalloc") && native_text.contains("Small classes"));
    app.handle_key(KeyCode::Char('b'));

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

#[test]
fn mimalloc_context_help_explains_bins_without_snmalloc_slab_semantics() {
    let mut app = app(&[fixture::source(&fixture::snapshot())]);
    for key in [KeyCode::Down, KeyCode::Enter, KeyCode::F(1)] {
        app.handle_key(key);
    }

    let text = render(&app, 180, 60);

    for expected in ["Mimalloc page classes", "pending remote frees", "Reserved / Capacity blocks"] {
        assert!(text.contains(expected), "missing {expected}\n{text}");
    }
    assert!(!text.contains("Small classes and slab geometry"));
}
