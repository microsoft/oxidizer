// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Mimalloc model presentation for the terminal viewer.

#[cfg(test)]
pub(crate) mod fixture;

use seismograph_model::heaps::{Freshness, MimallocClass, MimallocModel, MimallocObservationSource, MimallocOwner, SourceSummary};

const REGULAR_ABANDONED_BIN_COUNT: usize = 61;

pub(crate) const fn coverage(complete: bool) -> &'static str {
    if complete { "complete" } else { "PARTIAL / bounded, truncated" }
}

pub(crate) fn overview(model: &MimallocModel) -> Vec<String> {
    let summary = model.summary();
    let source = summary.source();
    vec![
        format!(
            "Mimalloc · session {} · round {} · capture {} ns · publication {}",
            source.session_id(),
            source.round(),
            source.captured_nanos(),
            if source.publication_enabled() { "enabled" } else { "disabled" }
        ),
        format!(
            "Heap owners: {} / {} · inventory {} · active {} · exited {}",
            source.retained_owners(),
            source.reported_owners(),
            coverage(source.owners_complete()),
            summary.active_owners(),
            summary.exited_owners(),
        ),
        format!(
            "Contributed this round {} · busy {} · unobserved {} · unavailable {}",
            summary.current_owners(),
            summary.busy_owners(),
            summary.unobserved_owners(),
            summary.unavailable_owners()
        ),
        format!(
            "Arena scan: {} arenas · {} · OS reservation {} B (arenas + direct OS, metadata already included)",
            model.global().arena_count(),
            coverage(model.global().arenas_complete()),
            summary.os_reserved_bytes(),
        ),
    ]
}

pub(crate) fn global_lines(model: &MimallocModel) -> Vec<String> {
    let global = model.global();
    let mut lines = vec![
        format!(
            "Arena scan: {} arenas · {}",
            global.arena_count(),
            coverage(global.arenas_complete())
        ),
        format!(
            "OS reservation: {} B (arenas + direct OS, metadata already included)",
            model.summary().os_reserved_bytes()
        ),
        format!("Arena reservation: {} B", global.reserved_bytes()),
        format!(
            "Arena bitmap commitment: {} B (includes tracked arena metadata)",
            global.committed_bytes()
        ),
        format!("Arena metadata: {} B (already included, do not add again)", global.metadata_bytes()),
        format!("Arena free slices: {}", global.free_slices()),
        format!(
            "Pending purge slices: {} (bits awaiting an attempt, not guaranteed purgeable)",
            global.pending_purge_slices()
        ),
        format!("Direct OS reservations: {}", global.os_allocations()),
        format!(
            "Direct OS reserved: {} B (includes metadata and padding)",
            global.os_reserved_bytes()
        ),
        format!(
            "Direct OS data committed: {} B (excludes metadata commitment)",
            global.os_committed_bytes()
        ),
        "Total OS commitment: UNKNOWN (direct OS metadata commitment is not recorded)".into(),
        "Resident / swapped memory: UNKNOWN. Bitmap commit is NOT physical residency.".into(),
        "Global scans read independent atomics. Values are not a simultaneous census.".into(),
        "INDEXED regular abandoned pages by class (bins 0..60, not live objects, excluded from owner queues):".into(),
    ];
    let mut any = false;
    for (index, pages) in global
        .abandoned_pages()
        .iter()
        .take(REGULAR_ABANDONED_BIN_COUNT)
        .enumerate()
        .filter(|(_, pages)| **pages != 0)
    {
        lines.push(format!("  class {index:2}: {pages} INDEXED regular abandoned pages"));
        any = true;
    }
    if !any {
        lines.push("  All INDEXED regular abandoned-page counts (bins 0..60) are zero in these independent observations.".into());
    }
    lines.push(
        "Unindexed abandoned pages: UNKNOWN (huge/singleton pages and some OS-backed pages). Zeros do not prove their absence.".into(),
    );
    lines
}

fn freshness(owner: &MimallocOwner) -> &'static str {
    if !owner.active() {
        return if owner.observation().is_some() {
            "EXITED / historical observation"
        } else {
            "EXITED / state unknown"
        };
    }
    match owner.freshness() {
        Freshness::Current => "contributed this round",
        Freshness::PreviousSession => "older session",
        Freshness::PreviousRound => "older round",
        Freshness::NewerThanCapture => "newer than capture",
        Freshness::Unknown => "unknown / unobserved",
        Freshness::PreviousLease => "historical observation",
        Freshness::IdleInspection => "idle inspection",
    }
}

const fn source_label(source: &MimallocObservationSource) -> &'static str {
    match source {
        MimallocObservationSource::Published => "published",
        MimallocObservationSource::Busy => "BUSY",
        MimallocObservationSource::Unobserved => "UNOBSERVED",
        MimallocObservationSource::Unavailable => "UNAVAILABLE",
    }
}

pub(crate) fn owner_label(owner: &MimallocOwner) -> String {
    format!(
        "Heap #{} · {} · {} · {}",
        owner.id(),
        if owner.active() { "active" } else { "exited" },
        source_label(owner.source()),
        freshness(owner)
    )
}

fn age(source: &SourceSummary, captured_nanos: u64) -> String {
    source
        .captured_nanos()
        .checked_sub(captured_nanos)
        .map_or_else(|| "unknown (newer than capture)".into(), |nanos| format!("{nanos} ns at capture"))
}

pub(crate) fn owner_lines(source: &SourceSummary, owner: &MimallocOwner) -> Vec<String> {
    let mut lines = vec![owner_label(owner)];
    match owner.source() {
        MimallocObservationSource::Busy => {
            lines.push("Publication slot BUSY. Any readable copy below is retained evidence, not a new observation.".into());
        }
        MimallocObservationSource::Unavailable => {
            lines.push("Diagnostic storage allocation failed. State is UNAVAILABLE, not measured zero.".into());
        }
        MimallocObservationSource::Unobserved => {
            lines.push("The owner did not publish readable state. State is UNOBSERVED, not measured zero.".into());
        }
        MimallocObservationSource::Published => {}
    }
    let Some(observation) = owner.observation() else {
        lines.push("Pages, block capacity, used blocks and free lists are UNKNOWN, not zero.".into());
        return lines;
    };
    if !owner.active() {
        lines.push(
            "Heap cleanup ended. This copy is historical and does not describe an active heap. Heap identifiers are never reused.".into(),
        );
    }
    lines.push(format!(
        "Contributor recorder thread {} · session {} · round {} · capture {} ns · age {}",
        observation.thread_id(),
        observation.session_id(),
        observation.round(),
        observation.captured_nanos(),
        age(source, observation.captured_nanos()),
    ));
    lines.push(format!(
        "Page walk: {} · free-list walk: {}",
        coverage(observation.pages_complete()),
        coverage(observation.free_lists_complete()),
    ));
    lines.push("Capacity is NOT application-live memory. Used blocks include uncollected pending remote frees.".into());
    lines.push("Queued pages exclude abandoned pages. Page counts and free-list counts have separate visit budgets.".into());
    lines
}

pub(crate) fn class_label(owner: &MimallocOwner, index: usize) -> String {
    let Some(observation) = owner.observation() else {
        return format!("Class {index:2} · UNKNOWN");
    };
    let class = &observation.classes()[index];
    format!(
        "Class {index:2} · block {} · pages {}/{} · used {} / capacity {}",
        block_bytes(class),
        class.observed_pages(),
        class.queued_pages(),
        class.used_blocks(),
        class.capacity_blocks()
    )
}

fn block_bytes(class: &MimallocClass) -> String {
    if class.block_bytes() == 0 {
        "variable / no fixed size".into()
    } else {
        format!("{} B", class.block_bytes())
    }
}

pub(crate) fn class_lines(source: &SourceSummary, owner: &MimallocOwner, index: usize) -> Vec<String> {
    let mut lines = owner_lines(source, owner);
    let Some(observation) = owner.observation() else {
        return lines;
    };
    let class = &observation.classes()[index];
    lines.extend([
        format!("Class {index}"),
        format!("Block size: {}", block_bytes(class)),
        if class.page_bytes() == 0 {
            "Backing page size: variable / no ordinary page size".into()
        } else {
            format!("Backing page size: {} B", class.page_bytes())
        },
        format!("Queued pages: {} (excludes abandoned pages)", class.queued_pages()),
        format!(
            "Observed pages: {} · {}",
            class.observed_pages(),
            coverage(observation.pages_complete())
        ),
        "Block counters below describe visited pages only, not omitted pages.".into(),
        format!("Reserved blocks: {} (includes uninitialized slots)", class.reserved_blocks()),
        format!("Initialized capacity blocks: {}", class.capacity_blocks()),
        format!("Used blocks: {} (includes uncollected pending remote frees)", class.used_blocks()),
        format!(
            "Allocation-ready free blocks: {} · {}",
            class.free_blocks(),
            coverage(observation.free_lists_complete())
        ),
        format!(
            "Locally deferred free blocks: {} · {}",
            class.local_free_blocks(),
            coverage(observation.free_lists_complete())
        ),
        format!("Retired pages: {} (active retirement countdown)", class.retired_pages()),
    ]);
    lines
}
