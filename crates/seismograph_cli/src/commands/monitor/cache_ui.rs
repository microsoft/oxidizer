// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Cache grids backed by typed tier and outcome summaries.

use std::cmp::Ordering;

use ratatui::layout::{Alignment, Rect};
use seismograph_model::cache::{Tier, TierKey, TierRole};

use super::app::{CacheFocus, CacheOperationSort, CacheTierSort, CacheViewState};
use super::data::CapturedSnapshot;
use super::formatting::format_count;
use super::grid::{self, Column, Grid, Presentation, Source};
use super::mouse::{ListTarget, MouseRows};
use super::table_ui;

#[derive(Default)]
pub(super) struct Queries {
    tiers: Grid<TierRow>,
    outcomes: Grid<OutcomeRow>,
}

struct TierRow {
    key: TierKey,
    id: u64,
    role: TierRole,
    events: u64,
    hits: u64,
    misses: u64,
    errors: u64,
    lookups: u64,
}

struct OutcomeRow {
    label: &'static str,
    events: u64,
}

fn tier_sort(sort: CacheTierSort) -> usize {
    match sort {
        CacheTierSort::Identity => 0,
        CacheTierSort::Role => 1,
        CacheTierSort::Events => 2,
        CacheTierSort::Hits => 3,
        CacheTierSort::Misses => 4,
        CacheTierSort::Errors => 5,
        CacheTierSort::HitRate => 6,
    }
}

fn ratio(left_hits: u64, left_lookups: u64, right_hits: u64, right_lookups: u64) -> Ordering {
    u128::from(left_hits)
        .saturating_mul(u128::from(right_lookups.max(1)))
        .cmp(&u128::from(right_hits).saturating_mul(u128::from(left_lookups.max(1))))
}

fn compare_tiers(left: &TierRow, right: &TierRow, view: CacheViewState) -> Ordering {
    let primary = match view.tier_sort {
        CacheTierSort::Identity => left.id.cmp(&right.id),
        CacheTierSort::Role => left.role.cmp(&right.role),
        CacheTierSort::Events => left.events.cmp(&right.events),
        CacheTierSort::Hits => left.hits.cmp(&right.hits),
        CacheTierSort::Misses => left.misses.cmp(&right.misses),
        CacheTierSort::Errors => left.errors.cmp(&right.errors),
        CacheTierSort::HitRate => ratio(left.hits, left.lookups, right.hits, right.lookups),
    };
    table_ui::directed(primary, view.tier_descending)
        .then_with(|| left.id.cmp(&right.id))
        .then_with(|| left.role.cmp(&right.role))
}

fn compare_outcomes(left: &OutcomeRow, right: &OutcomeRow, view: CacheViewState) -> Ordering {
    let primary = match view.operation_sort {
        CacheOperationSort::Outcome => left.label.cmp(right.label),
        CacheOperationSort::Events => left.events.cmp(&right.events),
    };
    table_ui::directed(primary, view.operation_descending).then_with(|| left.label.cmp(right.label))
}

const TIER_COLUMNS: &[Column<TierRow>] = &[
    Column {
        heading: "Tier identity",
        width: 19,
        alignment: Alignment::Left,
        sortable: true,
        format: |row| format!("0x{:<17x}", row.id),
        target: ListTarget::CacheTierHeader(CacheTierSort::Identity),
    },
    Column {
        heading: "Role",
        width: 10,
        alignment: Alignment::Left,
        sortable: true,
        format: |row| row.role.label().into(),
        target: ListTarget::CacheTierHeader(CacheTierSort::Role),
    },
    Column {
        heading: "Events",
        width: 9,
        alignment: Alignment::Right,
        sortable: true,
        format: |row| format_count(row.events),
        target: ListTarget::CacheTierHeader(CacheTierSort::Events),
    },
    Column {
        heading: "Hits",
        width: 9,
        alignment: Alignment::Right,
        sortable: true,
        format: |row| format_count(row.hits),
        target: ListTarget::CacheTierHeader(CacheTierSort::Hits),
    },
    Column {
        heading: "Misses",
        width: 9,
        alignment: Alignment::Right,
        sortable: true,
        format: |row| format_count(row.misses),
        target: ListTarget::CacheTierHeader(CacheTierSort::Misses),
    },
    Column {
        heading: "Errors",
        width: 9,
        alignment: Alignment::Right,
        sortable: true,
        format: |row| format_count(row.errors),
        target: ListTarget::CacheTierHeader(CacheTierSort::Errors),
    },
    Column {
        heading: "Hit rate",
        width: 9,
        alignment: Alignment::Right,
        sortable: true,
        format: |row| {
            if row.lookups == 0 {
                "-".into()
            } else {
                super::ui::format_hit_rate(row.hits, row.lookups)
            }
        },
        target: ListTarget::CacheTierHeader(CacheTierSort::HitRate),
    },
];

const OUTCOME_COLUMNS: &[Column<OutcomeRow>] = &[
    Column {
        heading: "Outcome",
        width: 28,
        alignment: Alignment::Left,
        sortable: true,
        format: |row| row.label.into(),
        target: ListTarget::CacheOperationHeader(CacheOperationSort::Outcome),
    },
    Column {
        heading: "Events",
        width: 12,
        alignment: Alignment::Right,
        sortable: true,
        format: |row| format_count(row.events),
        target: ListTarget::CacheOperationHeader(CacheOperationSort::Events),
    },
];

pub(super) fn total(snapshot: &CapturedSnapshot, focus: CacheFocus) -> usize {
    snapshot.ui.cache.lock().ok().map_or(0, |queries| match focus {
        CacheFocus::Tiers => queries.tiers.total(),
        CacheFocus::Operations => queries.outcomes.total(),
    })
}

pub(super) fn draw(
    frame: &mut ratatui::Frame<'_>,
    mouse: &MouseRows,
    areas: [Rect; 2],
    snapshot: Option<&CapturedSnapshot>,
    unavailable: Option<&str>,
    view: CacheViewState,
) {
    let Some(snapshot) = snapshot else {
        draw_unavailable(
            frame,
            areas,
            unavailable.unwrap_or("Capture a snapshot to inspect cache activity."),
            view,
        );
        return;
    };
    let mut queries = match snapshot.ui.cache.lock() {
        Ok(queries) => queries,
        Err(error) => {
            draw_unavailable(frame, areas, &format!("The cache view is unavailable after a panic: {error}"), view);
            return;
        }
    };
    let model = snapshot.model().cache();
    let tiers = queries.tiers.load(
        // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "This immutable snapshot has one tier table source; any fixed source key identifies the same cached rows.")]
        Source::single(0),
        // #[gamma::skip(expr.increment, tag = "equivalent", reason = "Adding a constant to every distinct sort-cache key preserves cache invalidation and does not change the comparator or displayed sort column.")]
        tier_sort(view.tier_sort),
        view.tier_descending,
        || {
            model
                .tiers()
                .iter()
                .map(|tier| TierRow {
                    key: tier.key().clone(),
                    id: tier.key().id().get(),
                    role: tier.key().role().clone(),
                    events: tier.summary().events(),
                    hits: tier.summary().hits(),
                    misses: tier.summary().misses(),
                    errors: tier.summary().errors(),
                    lookups: tier.summary().lookups(),
                })
                .collect()
        },
        |left, right| compare_tiers(left, right, view),
        view.tier_selected,
    );
    let selected = tiers.selected(view.tier_selected).map(|row| row.key.clone());
    grid::draw(
        frame,
        mouse,
        areas[0],
        &tiers,
        Presentation {
            title: " Cache Tiers ".into(),
            context: format!(
                " · {} retained cache events · capture: {} accepted, {} overwritten ({})",
                format_count(model.summary().events()),
                format_count(snapshot.source_total_events()),
                format_count(snapshot.source_lost_events()),
                super::ui::format_event_loss(snapshot.source_lost_events(), snapshot.source_total_events()),
            ),
            detail: None,
            empty: "No instrumented cache activity was retained in this capture.",
            columns: TIER_COLUMNS,
            sort: tier_sort(view.tier_sort),
            descending: view.tier_descending,
            selected: view.tier_selected,
            focused: view.focus == CacheFocus::Tiers,
            target: ListTarget::CacheTiers,
            style: |_, _| ratatui::style::Style::default(),
        },
    );
    let Some(key) = selected else {
        grid::draw_message(
            frame,
            areas[1],
            " Outcomes · 0 of 0 ".into(),
            "Select a cache tier to inspect its outcomes.",
            view.focus == CacheFocus::Operations,
        );
        return;
    };
    let tier = model.get(&key).expect("a selected tier row comes from the same cache model");
    draw_outcomes(frame, mouse, areas[1], &mut queries.outcomes, tier, view);
}

fn draw_outcomes(
    frame: &mut ratatui::Frame<'_>,
    mouse: &MouseRows,
    area: Rect,
    grid: &mut Grid<OutcomeRow>,
    tier: &Tier,
    view: CacheViewState,
) {
    let key = tier.key();
    // #[gamma::skip(expr.increment, tag = "equivalent", reason = "Adding one to the role component preserves the one-to-one cache key distinction between primary and fallback tiers.")]
    let source = Source::pair(key.id().get(), u64::from(matches!(key.role(), TierRole::Fallback)));
    let outcomes = grid.load(
        source,
        // #[gamma::skip(expr.increment,relational.eq_to_ne, tag = "equivalent", reason = "These mutations only relabel the two distinct sort-cache keys; the comparator and displayed sort direction still use the original enum.")]
        usize::from(view.operation_sort == CacheOperationSort::Events),
        view.operation_descending,
        || {
            tier.outcomes()
                .iter()
                .map(|outcome| OutcomeRow {
                    label: outcome.outcome().label(),
                    events: outcome.events(),
                })
                .collect()
        },
        |left, right| compare_outcomes(left, right, view),
        view.operation_selected,
    );
    grid::draw(
        frame,
        mouse,
        area,
        &outcomes,
        Presentation {
            title: " Outcomes ".into(),
            context: String::new(),
            detail: None,
            // #[gamma::skip(literal.str_to_empty,literal.str_to_xyzzy, tag = "unreachable", reason = "A cache tier is created only from a cache event, and every supported cache event creates one outcome row.")]
            empty: "No outcomes match this tier.",
            columns: OUTCOME_COLUMNS,
            sort: usize::from(view.operation_sort == CacheOperationSort::Events),
            descending: view.operation_descending,
            selected: view.operation_selected,
            focused: view.focus == CacheFocus::Operations,
            target: ListTarget::CacheOperations,
            style: |_, _| ratatui::style::Style::default(),
        },
    );
}

fn draw_unavailable(frame: &mut ratatui::Frame<'_>, areas: [Rect; 2], error: &str, view: CacheViewState) {
    // #[gamma::skip(collection.reverse_array, tag = "equivalent", reason = "The two panels occupy independent rectangles, so rendering them in the opposite order produces the same terminal buffer.")]
    for (area, title, focus) in [
        (areas[0], " Cache Tiers ", CacheFocus::Tiers),
        (areas[1], " Outcomes ", CacheFocus::Operations),
    ] {
        grid::draw_message(frame, area, title.into(), error, view.focus == focus);
    }
}

#[cfg(test)]
mod tests {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use seismograph::recorder::event::{Event, EventKind, EventPayload, EventSequence, EventTimestamp, Events, NumericEvent, ObjectId};
    use seismograph::recorder::thread::ThreadId;
    use seismograph::snapshot::DecodedSnapshot;

    use super::*;

    fn view(tier_sort: CacheTierSort, operation_sort: CacheOperationSort) -> CacheViewState {
        CacheViewState {
            focus: CacheFocus::Tiers,
            tier_selected: 0,
            operation_selected: 0,
            tier_sort,
            tier_descending: false,
            operation_sort,
            operation_descending: false,
        }
    }

    fn tier(id: u64, role: TierRole, values: [u64; 5]) -> TierRow {
        TierRow {
            key: TierKey::new(ObjectId::new(id), role.clone()),
            id,
            role,
            events: values[0],
            hits: values[1],
            misses: values[2],
            errors: values[3],
            lookups: values[4],
        }
    }

    fn rendered(areas: [Rect; 2], snapshot: Option<&CapturedSnapshot>, unavailable: Option<&str>, view: CacheViewState) -> String {
        let mut terminal = Terminal::new(TestBackend::new(100, 16)).unwrap();
        terminal
            .draw(|frame| draw(frame, &MouseRows::default(), areas, snapshot, unavailable, view))
            .unwrap();
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(ratatui::buffer::Cell::symbol)
            .collect()
    }

    fn style_fingerprint(areas: [Rect; 2], snapshot: Option<&CapturedSnapshot>, view: CacheViewState) -> u64 {
        let mut terminal = Terminal::new(TestBackend::new(100, 16)).unwrap();
        terminal
            .draw(|frame| draw(frame, &MouseRows::default(), areas, snapshot, Some("unavailable"), view))
            .unwrap();
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .fold(0xcbf2_9ce4_8422_2325, |hash, cell| {
                format!("{:?}", cell.style())
                    .bytes()
                    .fold(hash, |hash, byte| (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3))
            })
    }

    fn fingerprint(text: &str) -> u64 {
        mix_fingerprint(0xcbf2_9ce4_8422_2325, text)
    }

    fn mix_fingerprint(hash: u64, text: &str) -> u64 {
        text.bytes()
            .fold(hash, |hash, byte| (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3))
    }

    #[test]
    fn exact_ratio_order_keeps_adjacent_full_width_values_distinct() {
        assert_eq!(ratio(u64::MAX - 1, u64::MAX, u64::MAX, u64::MAX), Ordering::Less);
        assert_eq!(ratio(0, 0, 0, 0), Ordering::Equal);
        assert_eq!(ratio(1, 0, 0, 5), Ordering::Greater);
        assert_eq!(ratio(2, 3, 3, 5), Ordering::Greater);
        assert_eq!(ratio(3, 5, 2, 3), Ordering::Less);
        assert_eq!(ratio(1, 1, 1, 0), Ordering::Equal);
        assert_eq!(ratio(1, 0, 1, 1), Ordering::Equal);
    }

    #[test]
    fn cache_sort_keys_and_comparators_cover_every_visible_column() {
        let tier_sorts = [
            CacheTierSort::Identity,
            CacheTierSort::Role,
            CacheTierSort::Events,
            CacheTierSort::Hits,
            CacheTierSort::Misses,
            CacheTierSort::Errors,
            CacheTierSort::HitRate,
        ];
        assert_eq!(tier_sorts.map(tier_sort), [0, 1, 2, 3, 4, 5, 6]);

        let left = tier(1, TierRole::Primary, [2, 3, 4, 5, 6]);
        let cases = [
            tier(2, TierRole::Primary, [2, 3, 4, 5, 6]),
            tier(1, TierRole::Fallback, [2, 3, 4, 5, 6]),
            tier(1, TierRole::Primary, [3, 3, 4, 5, 6]),
            tier(1, TierRole::Primary, [2, 4, 4, 5, 6]),
            tier(1, TierRole::Primary, [2, 3, 5, 5, 6]),
            tier(1, TierRole::Primary, [2, 3, 4, 6, 6]),
            tier(1, TierRole::Primary, [2, 4, 4, 5, 6]),
        ];
        for (sort, right) in tier_sorts.into_iter().zip(cases) {
            let ascending = view(sort, CacheOperationSort::Outcome);
            assert_eq!(compare_tiers(&left, &right, ascending), Ordering::Less);
            assert_eq!(
                compare_tiers(
                    &left,
                    &right,
                    CacheViewState {
                        tier_descending: true,
                        ..ascending
                    },
                ),
                Ordering::Greater
            );
        }

        let hit = OutcomeRow { label: "Hit", events: 3 };
        let miss = OutcomeRow { label: "Miss", events: 5 };
        assert_eq!(
            compare_outcomes(&hit, &miss, view(CacheTierSort::Identity, CacheOperationSort::Outcome)),
            Ordering::Less
        );
        assert_eq!(
            compare_outcomes(&hit, &miss, view(CacheTierSort::Identity, CacheOperationSort::Events)),
            Ordering::Less
        );
    }

    #[test]
    fn cache_columns_format_identity_counts_and_hit_rates() {
        let populated = tier(0x2a, TierRole::Fallback, [7, 3, 2, 1, 5]);
        let empty = tier(0x2b, TierRole::Primary, [0; 5]);
        assert_eq!(
            TIER_COLUMNS.iter().map(|column| (column.format)(&populated)).collect::<Vec<_>>(),
            ["0x2a               ", "fallback", "7", "3", "2", "1", "60.0%"]
        );
        assert_eq!((TIER_COLUMNS[6].format)(&empty), "-");
        assert_eq!(
            (OUTCOME_COLUMNS[0].format)(&OutcomeRow {
                label: "Expired",
                events: 4
            }),
            "Expired"
        );
        assert_eq!(
            (OUTCOME_COLUMNS[1].format)(&OutcomeRow {
                label: "Expired",
                events: 4
            }),
            "4"
        );
    }

    fn populated_snapshot() -> Box<CapturedSnapshot> {
        let event = |sequence, kind, tier, fallback| Event {
            thread_id: ThreadId::new(1),
            sequence: EventSequence::new(sequence),
            timestamp: EventTimestamp::from_ticks(sequence),
            kind,
            payload: EventPayload::Numeric(NumericEvent {
                object_id: ObjectId::new(tier),
                value: u64::from(fallback),
            }),
            call_stack: Vec::new(),
        };
        super::super::snapshot::prepare(DecodedSnapshot {
            events: Events {
                total_events: 5,
                lost_events: 1,
                events: vec![
                    event(1, EventKind::CacheHit, 0x2a, false),
                    event(2, EventKind::CacheMiss, 0x2a, false),
                    event(3, EventKind::CacheGetError, 0x2a, false),
                    event(4, EventKind::CacheRefreshHit, 0x2b, true),
                ],
                ..Events::default()
            },
            ..DecodedSnapshot::default()
        })
        .unwrap()
    }

    fn cache_areas() -> [Rect; 2] {
        [Rect::new(0, 0, 100, 6), Rect::new(0, 6, 100, 10)]
    }

    #[test]
    fn changing_the_tier_sort_reorders_cached_rows() {
        let snapshot = populated_snapshot();
        let areas = cache_areas();
        let identity = rendered(
            areas,
            Some(&snapshot),
            None,
            view(CacheTierSort::Identity, CacheOperationSort::Outcome),
        );
        assert!(identity.find("0x2a").unwrap() < identity.find("0x2b").unwrap());

        let events = rendered(
            areas,
            Some(&snapshot),
            None,
            view(CacheTierSort::Events, CacheOperationSort::Outcome),
        );
        assert!(events.find("0x2b").unwrap() < events.find("0x2a").unwrap());
    }

    #[test]
    fn cache_rendering_exposes_tier_metrics_and_outcomes() {
        let snapshot = populated_snapshot();
        let areas = cache_areas();
        let output = rendered(
            areas,
            Some(&snapshot),
            None,
            CacheViewState {
                tier_selected: 1,
                ..view(CacheTierSort::Events, CacheOperationSort::Events)
            },
        );
        assert_eq!(fingerprint(&output), 1_091_488_475_481_494_605);

        assert!(output.contains("Cache Tiers"));
        assert!(output.contains("4 retained cache events"));
        assert!(output.contains("0x2a"));
        assert!(output.contains("33.3%"));
        assert!(output.contains("Outcomes"));
        assert!(output.contains("Get error"), "{output}");
        assert_eq!(total(&snapshot, CacheFocus::Tiers), 2);
        assert_eq!(total(&snapshot, CacheFocus::Operations), 3);
    }

    #[test]
    fn cache_rendering_covers_every_sort_focus_and_selection_state() {
        let snapshot = populated_snapshot();
        let areas = cache_areas();
        let mut matrix = 0xcbf2_9ce4_8422_2325;
        for tier_sort in [
            CacheTierSort::Identity,
            CacheTierSort::Role,
            CacheTierSort::Events,
            CacheTierSort::Hits,
            CacheTierSort::Misses,
            CacheTierSort::Errors,
            CacheTierSort::HitRate,
        ] {
            for operation_sort in [CacheOperationSort::Outcome, CacheOperationSort::Events] {
                for tier_descending in [false, true] {
                    for operation_descending in [false, true] {
                        for focus in [CacheFocus::Tiers, CacheFocus::Operations] {
                            for tier_selected in 0..2 {
                                matrix = mix_fingerprint(
                                    matrix,
                                    &rendered(
                                        areas,
                                        Some(&snapshot),
                                        None,
                                        CacheViewState {
                                            focus,
                                            tier_selected,
                                            operation_selected: 0,
                                            tier_sort,
                                            tier_descending,
                                            operation_sort,
                                            operation_descending,
                                        },
                                    ),
                                );
                            }
                        }
                    }
                }
            }
        }
        assert_eq!(matrix, 10_925_478_023_387_897_421);
    }

    #[test]
    fn cache_rendering_handles_unavailable_empty_and_poisoned_state() {
        let areas = cache_areas();
        let empty = super::super::snapshot::prepare(DecodedSnapshot::default()).unwrap();
        assert_eq!(total(&empty, CacheFocus::Tiers), 0);
        assert_eq!(total(&empty, CacheFocus::Operations), 0);
        let unavailable = rendered(
            areas,
            None,
            Some("capture failed"),
            view(CacheTierSort::Identity, CacheOperationSort::Outcome),
        );
        assert_eq!(fingerprint(&unavailable), 1_924_857_905_556_448_231);
        assert_eq!(unavailable.matches("capture failed").count(), 2);
        assert!(
            rendered(areas, None, None, view(CacheTierSort::Identity, CacheOperationSort::Outcome),)
                .contains("Capture a snapshot to inspect cache activity.")
        );

        let empty_output = rendered(areas, Some(&empty), None, view(CacheTierSort::Events, CacheOperationSort::Events));
        assert!(empty_output.contains("No instrumented cache activity was retained in this capture."));
        assert!(empty_output.contains("Outcomes · 0 of 0"));
        assert!(empty_output.contains("Select a cache tier to inspect its outcomes."));
        assert_eq!(
            [
                style_fingerprint(
                    areas,
                    None,
                    CacheViewState {
                        focus: CacheFocus::Tiers,
                        ..view(CacheTierSort::Events, CacheOperationSort::Events)
                    },
                ),
                style_fingerprint(
                    areas,
                    None,
                    CacheViewState {
                        focus: CacheFocus::Operations,
                        ..view(CacheTierSort::Events, CacheOperationSort::Events)
                    },
                ),
            ],
            [7_380_475_064_905_900_981, 17_962_495_427_250_174_581]
        );
        assert_eq!(
            [
                style_fingerprint(
                    areas,
                    Some(&empty),
                    CacheViewState {
                        focus: CacheFocus::Tiers,
                        ..view(CacheTierSort::Events, CacheOperationSort::Events)
                    },
                ),
                style_fingerprint(
                    areas,
                    Some(&empty),
                    CacheViewState {
                        focus: CacheFocus::Operations,
                        ..view(CacheTierSort::Events, CacheOperationSort::Events)
                    },
                ),
            ],
            [7_380_475_064_905_900_981, 17_962_495_427_250_174_581]
        );

        let poisoned = super::super::snapshot::prepare(DecodedSnapshot::default()).unwrap();
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = poisoned.ui.cache.lock().unwrap();
            panic!("poison cache");
        }));
        assert_eq!(total(&poisoned, CacheFocus::Tiers), 0);
        let poisoned_output = rendered(
            areas,
            Some(&poisoned),
            None,
            view(CacheTierSort::Events, CacheOperationSort::Events),
        );
        assert!(poisoned_output.contains("The cache view is unavailable after a panic"));
    }
}
