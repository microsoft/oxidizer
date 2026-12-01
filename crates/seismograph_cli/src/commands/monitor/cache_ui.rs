// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Cache grids backed by typed tier and outcome summaries.

use std::cmp::Ordering;

use ratatui::layout::{Alignment, Rect};
use seismograph_model::EnumExt;
use seismograph_model::cache::{TierKey, TierRole};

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
        format: |row| match row.role {
            TierRole::Primary => "primary".into(),
            TierRole::Fallback => "fallback".into(),
        },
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
    let model = snapshot.model_view().cache();
    let tiers = queries.tiers.load(
        Source::single(0),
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
    let source = Source::pair(key.id().get(), u64::from(matches!(key.role(), TierRole::Fallback)));
    let outcomes = queries.outcomes.load(
        source,
        usize::from(view.operation_sort == CacheOperationSort::Events),
        view.operation_descending,
        || {
            tier.outcomes()
                .iter()
                .map(|outcome| OutcomeRow {
                    label: outcome
                        .outcome()
                        .event_kind()
                        .caption()
                        .expect("typed cache outcomes always have a catalog caption"),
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
        areas[1],
        &outcomes,
        Presentation {
            title: " Outcomes ".into(),
            context: String::new(),
            detail: None,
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
    for (area, title, focus) in [
        (areas[0], " Cache Tiers ", CacheFocus::Tiers),
        (areas[1], " Outcomes ", CacheFocus::Operations),
    ] {
        grid::draw_message(frame, area, title.into(), error, view.focus == focus);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_ratio_order_keeps_adjacent_full_width_values_distinct() {
        assert_eq!(ratio(u64::MAX - 1, u64::MAX, u64::MAX, u64::MAX), Ordering::Less);
    }
}
