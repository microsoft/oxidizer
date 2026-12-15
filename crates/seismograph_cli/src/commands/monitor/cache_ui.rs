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
    let sort = tier_sort(view.tier_sort);
    let tiers = queries.tiers.load(
        // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "This immutable snapshot has one tier table source; any fixed source key identifies the same cached rows.")]
        Source::single(0),
        // #[gamma::skip(expr.increment, tag = "equivalent", reason = "Adding one to every cache sort key preserves equality. The displayed sort uses the original index.")]
        sort,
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
            sort,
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
    use ratatui::style::Color;
    use seismograph::recorder::event::{Event, EventKind, EventPayload, EventSequence, EventTimestamp, Events, NumericEvent, ObjectId};
    use seismograph::recorder::thread::ThreadId;
    use seismograph::snapshot::DecodedSnapshot;

    use super::*;

    const TIER_SORTS: [CacheTierSort; 7] = [
        CacheTierSort::Identity,
        CacheTierSort::Role,
        CacheTierSort::Events,
        CacheTierSort::Hits,
        CacheTierSort::Misses,
        CacheTierSort::Errors,
        CacheTierSort::HitRate,
    ];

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

    fn draw_terminal(
        areas: [Rect; 2],
        snapshot: Option<&CapturedSnapshot>,
        unavailable: Option<&str>,
        view: CacheViewState,
    ) -> Terminal<TestBackend> {
        let mut terminal = Terminal::new(TestBackend::new(100, 16)).unwrap();
        terminal
            .draw(|frame| draw(frame, &MouseRows::default(), areas, snapshot, unavailable, view))
            .unwrap();
        terminal
    }

    fn rendered(areas: [Rect; 2], snapshot: Option<&CapturedSnapshot>, unavailable: Option<&str>, view: CacheViewState) -> String {
        super::super::test_ui::buffer_text(&draw_terminal(areas, snapshot, unavailable, view))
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
        for sort in TIER_SORTS {
            assert_eq!(TIER_COLUMNS[tier_sort(sort)].target, ListTarget::CacheTierHeader(sort));
        }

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
        for (sort, right) in TIER_SORTS.into_iter().zip(cases) {
            for (tier_descending, expected) in [(false, Ordering::Less), (true, Ordering::Greater)] {
                assert_eq!(
                    compare_tiers(
                        &left,
                        &right,
                        CacheViewState {
                            tier_descending,
                            ..view(sort, CacheOperationSort::Outcome)
                        },
                    ),
                    expected,
                    "{sort:?} descending={tier_descending}"
                );
            }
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
    fn cache_tier_columns_format_identity_counts_and_hit_rates() {
        let populated = tier(0x2a, TierRole::Fallback, [7, 3, 2, 1, 5]);
        let empty = tier(0x2b, TierRole::Primary, [0; 5]);
        assert_eq!(
            TIER_COLUMNS.iter().map(|column| (column.format)(&populated)).collect::<Vec<_>>(),
            ["0x2a               ", "fallback", "7", "3", "2", "1", "60.0%"]
        );
        assert_eq!((TIER_COLUMNS[6].format)(&empty), "-");
    }

    fn populated_snapshot() -> Box<CapturedSnapshot> {
        let event = |sequence, kind, tier, fallback| {
            Event::new(
                ThreadId::new(1),
                EventSequence::new(sequence),
                kind,
                EventPayload::Numeric(NumericEvent::new(ObjectId::new(tier)).value(u64::from(fallback))),
            )
            .timestamp(EventTimestamp::from_ticks(sequence))
        };
        super::super::snapshot::prepare({
            let mut value = DecodedSnapshot::new();
            value.events = {
                let mut value = Events::new();
                value.total_events = 5;
                value.lost_events = 1;
                value.events = vec![
                    event(1, EventKind::CacheHit, 0x2a, false),
                    event(2, EventKind::CacheMiss, 0x2a, false),
                    event(3, EventKind::CacheGetError, 0x2a, false),
                    event(4, EventKind::CacheRefreshHit, 0x2b, true),
                ];
                value
            };
            value
        })
        .unwrap()
    }

    fn cache_areas() -> [Rect; 2] {
        [Rect::new(0, 0, 100, 6), Rect::new(0, 6, 100, 10)]
    }

    #[test]
    fn cache_sorting_reorders_cached_tier_and_outcome_rows() {
        let snapshot = populated_snapshot();
        let mut matrix = Vec::new();
        for tier_sort in TIER_SORTS {
            for tier_descending in [false, true] {
                let text = rendered(
                    cache_areas(),
                    Some(&snapshot),
                    None,
                    CacheViewState {
                        tier_descending,
                        ..view(tier_sort, CacheOperationSort::Outcome)
                    },
                );
                matrix.push(format!("tiers by {tier_sort:?}, descending={tier_descending}"));
                // Skip the size line and the top border; keep the header and both tier rows.
                matrix.extend(text.lines().skip(2).take(3).map(str::to_owned));
            }
        }
        for tier_selected in 0..2 {
            for operation_sort in [CacheOperationSort::Outcome, CacheOperationSort::Events] {
                for operation_descending in [false, true] {
                    let text = rendered(
                        cache_areas(),
                        Some(&snapshot),
                        None,
                        CacheViewState {
                            tier_selected,
                            operation_descending,
                            ..view(CacheTierSort::Identity, operation_sort)
                        },
                    );
                    matrix.push(format!(
                        "tier {tier_selected} outcomes by {operation_sort:?}, descending={operation_descending}"
                    ));
                    // Skip the size line, the tier panel, and the outcome border; keep the header and rows.
                    matrix.extend(text.lines().skip(8).take(4).map(str::to_owned));
                }
            }
        }
        insta::assert_snapshot!("cache_sort_matrix", matrix.join("\n"));
    }

    #[test]
    fn cache_rendering_exposes_tier_metrics_and_outcomes() {
        let snapshot = populated_snapshot();
        let areas = cache_areas();
        let terminal = draw_terminal(
            areas,
            Some(&snapshot),
            None,
            CacheViewState {
                tier_selected: 1,
                ..view(CacheTierSort::Events, CacheOperationSort::Events)
            },
        );
        insta::assert_snapshot!("cache_metrics_and_outcomes", super::super::test_ui::buffer_text(&terminal));
        assert_eq!(terminal.backend().buffer()[(0, 6)].fg, Color::DarkGray);
        assert_eq!(total(&snapshot, CacheFocus::Tiers), 2);
        assert_eq!(total(&snapshot, CacheFocus::Operations), 3);
    }

    #[test]
    fn cache_rendering_handles_unavailable_empty_and_poisoned_state() {
        let areas = cache_areas();
        let empty = super::super::snapshot::prepare(DecodedSnapshot::default()).unwrap();
        assert_eq!(total(&empty, CacheFocus::Tiers), 0);
        assert_eq!(total(&empty, CacheFocus::Operations), 0);
        let identity = view(CacheTierSort::Identity, CacheOperationSort::Outcome);
        let events = view(CacheTierSort::Events, CacheOperationSort::Events);
        insta::assert_snapshot!("cache_unavailable", rendered(areas, None, Some("capture failed"), identity));
        insta::assert_snapshot!("cache_without_snapshot", rendered(areas, None, None, identity));
        insta::assert_snapshot!("cache_empty", rendered(areas, Some(&empty), None, events));

        for capture in [None, Some(&*empty)] {
            for (focus, borders) in [
                (CacheFocus::Tiers, [Color::Cyan, Color::DarkGray]),
                (CacheFocus::Operations, [Color::DarkGray, Color::Cyan]),
            ] {
                let terminal = draw_terminal(areas, capture, Some("unavailable"), CacheViewState { focus, ..events });
                let buffer = terminal.backend().buffer();
                assert_eq!(
                    [buffer[(0, 0)].style().fg, buffer[(0, 6)].style().fg],
                    borders.map(Some),
                    "{focus:?} with snapshot={}",
                    capture.is_some()
                );
            }
        }

        let poisoned = super::super::snapshot::prepare(DecodedSnapshot::default()).unwrap();
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = poisoned.ui.cache.lock().unwrap();
            panic!("poison cache");
        }));
        assert_eq!(total(&poisoned, CacheFocus::Tiers), 0);
        insta::assert_snapshot!("cache_poisoned", rendered(areas, Some(&poisoned), None, events));
    }
}
