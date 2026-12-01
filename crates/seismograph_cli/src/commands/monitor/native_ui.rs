// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Native allocator navigation and structural presentation.

use std::borrow::Cow;

use crossterm::event::KeyCode;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Style};
use ratatui::widgets::{Block, Borders, List, ListItem, ListState, Paragraph};
use seismograph_model::heaps::{Freshness, NativeHeapModel, NativeObservation, NativeObservationSource, NativeOwner, NativeRanges};

use super::help::Context;
use super::mouse::{ListTarget, MouseRows};
use super::table_ui;
use super::ui::wrapped_detail_with_limit;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum Depth {
    #[default]
    Root,
    Memory,
    MemoryDetail,
    Subsystems,
    Classes,
    Class,
    Detail,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct Navigation {
    pub(super) root: usize,
    pub(super) selected_owner: Option<u64>,
    pub(super) subsystem: usize,
    pub(super) class: usize,
    pub(super) memory: usize,
    pub(super) scroll: usize,
    pub(super) depth: Depth,
}

const SUBSYSTEMS: [&str; 6] = [
    "Small classes",
    "Large ranges",
    "Local ranges",
    "Metadata cache",
    "Remote returns",
    "Observation",
];
const MEMORY: [&str; 4] = ["Reserved", "Committed", "Resident", "Swapped"];

impl Navigation {
    pub(super) fn reconcile(&mut self, snapshot: Option<&NativeHeapModel>) {
        if let Some(id) = self.selected_owner {
            if let Some(index) = snapshot.and_then(|snapshot| snapshot.owners().iter().position(|owner| owner.id() == id)) {
                self.root = index + 2;
            } else {
                self.root = 0;
                self.depth = Depth::Root;
                self.selected_owner = None;
                self.scroll = 0;
            }
        } else {
            self.root = self.root.min(snapshot.map_or(1, |snapshot| snapshot.owners().len() + 1));
            self.remember_owner(snapshot);
        }
    }

    fn remember_owner(&mut self, snapshot: Option<&NativeHeapModel>) {
        self.selected_owner = self
            .root
            .checked_sub(2)
            .and_then(|index| snapshot.and_then(|snapshot| snapshot.owners().get(index)))
            .map(NativeOwner::id);
    }

    pub(super) fn key(&mut self, key: KeyCode, snapshot: Option<&NativeHeapModel>) -> bool {
        if snapshot.is_some() {
            self.reconcile(snapshot);
        }
        let count = match self.depth {
            Depth::Root => snapshot.map_or(2, |snapshot| snapshot.owners().len() + 2),
            Depth::Memory => MEMORY.len(),
            Depth::Subsystems => SUBSYSTEMS.len(),
            Depth::Classes => seismograph_rallocator::native::CLASS_COUNT,
            Depth::Class | Depth::Detail | Depth::MemoryDetail => 0,
        };
        if matches!(key, KeyCode::Esc | KeyCode::Backspace) {
            return self.back();
        }
        if key == KeyCode::Enter {
            self.depth = match self.depth {
                Depth::Root if self.root == 0 => Depth::Memory,
                Depth::Root if self.root == 1 => Depth::Detail,
                Depth::Root => Depth::Subsystems,
                Depth::Memory => Depth::MemoryDetail,
                Depth::Subsystems if self.subsystem == 0 => Depth::Classes,
                Depth::Subsystems => Depth::Detail,
                Depth::Classes => Depth::Class,
                depth => depth,
            };
            self.scroll = 0;
            return true;
        }
        if count == 0 && matches!(key, KeyCode::PageUp | KeyCode::PageDown) {
            self.scroll = if key == KeyCode::PageUp {
                self.scroll.saturating_sub(5)
            } else {
                self.scroll.saturating_add(5)
            };
            return true;
        }
        if count == 0 {
            self.scroll = match key {
                KeyCode::Up => self.scroll.saturating_sub(1),
                KeyCode::Down => self.scroll.saturating_add(1),
                KeyCode::Home => 0,
                KeyCode::End => usize::MAX,
                _ => return false,
            };
        } else {
            let selected = match self.depth {
                Depth::Root => &mut self.root,
                Depth::Memory => &mut self.memory,
                Depth::Subsystems => &mut self.subsystem,
                _ => &mut self.class,
            };
            *selected = match key {
                KeyCode::Up => selected.saturating_sub(1),
                KeyCode::Down => selected.saturating_add(1).min(count - 1),
                KeyCode::Home => 0,
                KeyCode::End => count - 1,
                KeyCode::PageUp => selected.saturating_sub(5),
                KeyCode::PageDown => selected.saturating_add(5).min(count - 1),
                _ => return false,
            };
            self.scroll = 0;
            if self.depth == Depth::Root {
                self.subsystem = 0;
                self.class = 0;
                self.remember_owner(snapshot);
            }
        }
        true
    }

    fn back(&mut self) -> bool {
        self.depth = match self.depth {
            Depth::Root => return false,
            Depth::MemoryDetail => Depth::Memory,
            Depth::Class => Depth::Classes,
            Depth::Classes => Depth::Subsystems,
            Depth::Detail if self.root >= 2 => Depth::Subsystems,
            _ => Depth::Root,
        };
        self.scroll = 0;
        true
    }

    pub(super) fn click(&mut self, target: ListTarget, index: usize) {
        self.scroll = 0;
        match target {
            ListTarget::HeapBuckets => {
                self.root = index;
                self.selected_owner = None;
                self.depth = Depth::Root;
                self.subsystem = 0;
                self.class = 0;
            }
            ListTarget::NativeSubsystems => {
                self.subsystem = index;
                self.depth = Depth::Subsystems;
            }
            ListTarget::NativeClasses => {
                self.class = index;
                self.depth = Depth::Classes;
            }
            ListTarget::NativeMemory => {
                self.memory = index;
                self.depth = Depth::Memory;
            }
            _ => {}
        }
    }

    pub(super) fn focus_list(&mut self, target: ListTarget) {
        self.depth = match target {
            ListTarget::HeapBuckets => Depth::Root,
            ListTarget::NativeSubsystems => Depth::Subsystems,
            ListTarget::NativeClasses => Depth::Classes,
            ListTarget::NativeMemory => Depth::Memory,
            _ => self.depth,
        };
    }

    pub(super) const fn help(self) -> Context {
        if self.root == 0 {
            return Context::NativeMemory;
        }
        if self.root == 1 {
            return Context::NativeGlobal;
        }
        match self.depth {
            Depth::Root => Context::NativeOwner,
            Depth::Classes | Depth::Class => Context::NativeClasses,
            _ => match self.subsystem {
                0 => Context::NativeClasses,
                1 => Context::NativeRanges,
                2 | 3 => Context::NativeCaches,
                4 => Context::NativeReturns,
                _ => Context::NativeObservation,
            },
        }
    }
}

pub(super) fn bytes(value: u128) -> String {
    let units = ["B", "KiB", "MiB", "GiB", "TiB", "PiB", "EiB"];
    let mut unit = 0;
    let mut scale = 1_u128;
    while unit + 1 < units.len() && value / scale >= 1024 {
        scale *= 1024;
        unit += 1;
    }
    if unit == 0 {
        format!("{value} B")
    } else {
        let fraction = ((value % scale) * 100 + scale / 2) / scale;
        format!("{}.{:02} {}", value / scale + fraction / 100, fraction % 100, units[unit])
    }
}

pub(super) fn badge(owner: &NativeOwner) -> &'static str {
    match owner.source() {
        NativeObservationSource::Busy => match owner.freshness() {
            Freshness::Unknown | Freshness::Current | Freshness::IdleInspection => "Busy",
            _ => "Busy / Older",
        },
        NativeObservationSource::Unavailable => "Unavailable",
        _ => match owner.freshness() {
            Freshness::Unknown => "Unknown",
            Freshness::Current | Freshness::IdleInspection => "Observed",
            _ => "Older",
        },
    }
}

fn owner_label(snapshot: &NativeHeapModel, index: usize) -> String {
    let owner = &snapshot.owners()[index];
    format!(
        "Owner {} {} [{}]",
        index + 1,
        if owner.leased() { "Active" } else { "Idle" },
        badge(owner)
    )
}

pub(super) fn frame(title: String, focused: bool) -> Block<'static> {
    Block::default()
        .title(title)
        .borders(Borders::ALL)
        .border_style(Style::default().fg(if focused { Color::Cyan } else { Color::DarkGray }))
}

pub(super) fn list<'a>(
    terminal: &mut ratatui::Frame<'_>,
    mouse: &MouseRows,
    area: Rect,
    labels: (usize, impl FnMut(usize) -> Cow<'a, str>),
    selected: usize,
    target: ListTarget,
    block: Block<'static>,
) {
    let (count, mut label) = labels;
    let selected = selected.min(count.saturating_sub(1));
    let visible = usize::from(block.inner(area).height).max(1);
    let first = selected.saturating_sub(visible - 1);
    let rows = (first..count).take(visible).map(|index| ListItem::new(label(index)));
    let mut state = ListState::default().with_selected(Some(selected - first));
    terminal.render_stateful_widget(
        List::new(rows)
            .block(block)
            .highlight_symbol("› ")
            .highlight_style(table_ui::selection_style(true)),
        area,
        &mut state,
    );
    mouse.register(area, 0, first + state.offset(), count, target);
}

pub(super) fn draw(
    terminal: &mut ratatui::Frame<'_>,
    mouse: &MouseRows,
    area: Rect,
    snapshot: Option<&NativeHeapModel>,
    unavailable: Option<&str>,
    mut nav: Navigation,
) {
    nav.reconcile(snapshot);
    let [top, body] = Layout::vertical([Constraint::Length(11), Constraint::Min(5)]).areas(area);
    draw_flow(terminal, top, snapshot, unavailable.is_some());
    let [left, right] =
        Layout::horizontal([Constraint::Length(area.width.saturating_sub(40).clamp(18, 34)), Constraint::Min(15)]).areas(body);
    let labels = (snapshot.map_or(2, |snapshot| snapshot.owners().len() + 2), |index| match index {
        0 => Cow::Borrowed("Memory"),
        1 => Cow::Borrowed("Global backend"),
        _ => Cow::Owned(owner_label(
            snapshot.expect("owner rows are included in the range only when a snapshot is present"),
            index - 2,
        )),
    });
    list(
        terminal,
        mouse,
        left,
        labels,
        nav.root,
        ListTarget::HeapBuckets,
        frame(" Allocator ".into(), nav.depth == Depth::Root),
    );
    if let Some(error) = unavailable {
        let lines = error.lines().map(str::to_owned).collect::<Vec<_>>();
        detail(
            terminal,
            mouse,
            right,
            " Source / capture error ".into(),
            &lines,
            nav.scroll,
            nav.depth != Depth::Root,
        );
        return;
    }
    let Some(snapshot) = snapshot else {
        draw_unknown(terminal, mouse, right, nav);
        return;
    };
    if nav.root == 0 {
        draw_memory(terminal, mouse, right, snapshot, nav);
    } else if nav.root == 1 {
        detail(
            terminal,
            mouse,
            right,
            " Global backend ".into(),
            &global_lines(snapshot),
            nav.scroll,
            nav.depth != Depth::Root,
        );
    } else if let Some(owner) = snapshot.owners().get(nav.root - 2) {
        draw_owner(terminal, mouse, right, snapshot, owner, nav);
    }
}

fn draw_unknown(terminal: &mut ratatui::Frame<'_>, mouse: &MouseRows, area: Rect, nav: Navigation) {
    if nav.root != 0 {
        detail(
            terminal,
            mouse,
            area,
            " Global backend ".into(),
            &["Unknown".into()],
            0,
            nav.depth != Depth::Root,
        );
        return;
    }
    let [choices, data] = Layout::horizontal([Constraint::Length(17), Constraint::Min(10)]).areas(area);
    list(
        terminal,
        mouse,
        choices,
        (MEMORY.len(), |index| Cow::Borrowed(MEMORY[index])),
        nav.memory,
        ListTarget::NativeMemory,
        frame(" Memory ".into(), nav.depth == Depth::Memory),
    );
    detail(
        terminal,
        mouse,
        data,
        format!(" {} · F1 ", MEMORY[nav.memory.min(3)]),
        &["— [Unknown]".into()],
        0,
        nav.depth == Depth::MemoryDetail,
    );
}

fn observation_counts(snapshot: &NativeHeapModel) -> String {
    let mut counts = [0_usize; 5];
    for owner in snapshot.owners() {
        let index = match owner.source() {
            NativeObservationSource::Busy => 3,
            NativeObservationSource::Unavailable => 4,
            _ => match owner.freshness() {
                Freshness::Current | Freshness::IdleInspection => 0,
                Freshness::Unknown => 2,
                _ => 1,
            },
        };
        counts[index] += 1;
    }
    format!(
        "Observed {}  Older {}  Unknown {}  Busy {}  Unavailable {}",
        counts[0], counts[1], counts[2], counts[3], counts[4]
    )
}

fn draw_flow(terminal: &mut ratatui::Frame<'_>, area: Rect, snapshot: Option<&NativeHeapModel>, error: bool) {
    let lines = snapshot.map_or_else(
        || vec!["OS reserved  — [Unknown]".into(), "OS → Global backend → Owner frontends".into()],
        |snapshot| {
            let global = snapshot.global();
            let summary = snapshot.summary();
            let total = u128::from(global.reserved_bytes()) + u128::from(global.pagemap_reserved_bytes());
            let mut lines = vec![
                format!("OS reserved       {}", bytes(total)),
                format!(
                    "Allocator ranges  {}    Page-map VA  {}",
                    bytes(global.reserved_bytes().into()),
                    bytes(global.pagemap_reserved_bytes().into())
                ),
                format!(
                    "Owners {} / {} [{}]   Active {}   Idle {}",
                    snapshot.owners().len(),
                    summary.source().reported_owners(),
                    coverage(summary.source().owners_complete()),
                    snapshot.owners().iter().filter(|owner| owner.leased()).count(),
                    snapshot.owners().iter().filter(|owner| !owner.leased()).count(),
                ),
                observation_counts(snapshot),
            ];
            if area.width >= 100 {
                lines.extend([
                    "┌───────────┐       ┌────────────────┐       ┌─────────────────┐".into(),
                    "│    OS     │ ────› │ Global backend │ ────› │ Owner frontends │".into(),
                    "└───────────┘       └────────────────┘       └────────┬────────┘".into(),
                    "     ‹── Cached ranges              Small slabs · Large ranges · Local caches ⇄ Returns".into(),
                ]);
            } else {
                lines.extend([
                    "OS → Global backend → Owners".into(),
                    "       ↳ Slabs · Ranges · Caches ⇄ Returns".into(),
                ]);
            }
            lines
        },
    );
    terminal.render_widget(
        Paragraph::new(lines.join("\n"))
            .block(
                frame(
                    if error {
                        " Native allocator [Error] ".into()
                    } else {
                        " Native allocator ".into()
                    },
                    false,
                )
                .border_style(Style::default().fg(if error { Color::Red } else { Color::DarkGray })),
            )
            .wrap(ratatui::widgets::Wrap { trim: false }),
        area,
    );
}

pub(super) fn detail(
    terminal: &mut ratatui::Frame<'_>,
    mouse: &MouseRows,
    area: Rect,
    title: String,
    lines: &[String],
    scroll: usize,
    focused: bool,
) {
    let (paragraph, limit) = wrapped_detail_with_limit(lines, frame(title, focused), area, scroll);
    mouse.native_scroll_limit.set(limit);
    terminal.render_widget(paragraph, area);
}

fn global_lines(snapshot: &NativeHeapModel) -> Vec<String> {
    let global = snapshot.global();
    let mut lines = vec![
        format!("Allocator ranges   {}", bytes(global.reserved_bytes().into())),
        format!("Page-map VA        {}", bytes(global.pagemap_reserved_bytes().into())),
        format!(
            "Cached capacity    {} [{}]",
            bytes(global.ranges().observed_bytes()),
            coverage(global.ranges().complete())
        ),
        format!("Local boundary     {}", bytes(global.local_limit_bytes().into())),
        format!("Refill ceiling     {}", bytes(global.global_refill_bytes().into())),
        String::new(),
    ];
    lines.extend(range_bins(global.ranges()));
    lines
}

fn coverage(complete: bool) -> &'static str {
    if complete { "Complete" } else { "Partial" }
}

fn draw_memory(terminal: &mut ratatui::Frame<'_>, mouse: &MouseRows, area: Rect, snapshot: &NativeHeapModel, nav: Navigation) {
    let [choices, data] = Layout::horizontal([Constraint::Length(17), Constraint::Min(10)]).areas(area);
    list(
        terminal,
        mouse,
        choices,
        (MEMORY.len(), |index| Cow::Borrowed(MEMORY[index])),
        nav.memory,
        ListTarget::NativeMemory,
        frame(" Memory ".into(), nav.depth == Depth::Memory),
    );
    let lines = if nav.memory == 0 {
        let global = snapshot.global();
        let total = u128::from(global.reserved_bytes()) + u128::from(global.pagemap_reserved_bytes());
        vec![
            format!("OS reserved        {}", bytes(total)),
            format!("Allocator ranges   {}", bytes(global.reserved_bytes().into())),
            format!("Page-map VA        {}", bytes(global.pagemap_reserved_bytes().into())),
            String::new(),
            reservation_bar(snapshot),
            "▓ Allocator ranges   ░ Page-map VA".into(),
            String::new(),
            format!(
                "Global cached      {} [{}]",
                bytes(global.ranges().observed_bytes()),
                coverage(global.ranges().complete())
            ),
        ]
    } else {
        vec![format!("{}             — [Unknown]", MEMORY[nav.memory.min(3)])]
    };
    detail(
        terminal,
        mouse,
        data,
        format!(" {} · F1 ", MEMORY[nav.memory.min(3)]),
        &lines,
        nav.scroll,
        nav.depth == Depth::MemoryDetail,
    );
}

fn reservation_bar(snapshot: &NativeHeapModel) -> String {
    let allocator = u128::from(snapshot.global().reserved_bytes());
    let total = allocator + u128::from(snapshot.global().pagemap_reserved_bytes());
    if total == 0 {
        return "OS reserved  0 B".into();
    }
    let cells = usize::try_from(allocator * 24 / total).unwrap_or(24);
    format!("{}{}", "▓".repeat(cells), "░".repeat(24 - cells))
}

fn owner_overview(owner: &NativeOwner) -> Vec<String> {
    let Some(observation) = owner.observation() else {
        return vec![format!("[{}]", badge(owner))];
    };
    let slabs = observation
        .classes()
        .iter()
        .map(|class| u128::from(class.observed_slabs()))
        .sum::<u128>();
    let capacity = observation
        .classes()
        .iter()
        .try_fold(0_u128, |total, class| {
            total.checked_add(u128::from(class.slab_bytes()) * u128::from(class.observed_slabs()))
        })
        .map_or_else(|| "— [Unknown]".into(), bytes);
    vec![
        "Global backend → Local ranges → Small slabs / Large ranges".into(),
        "                      Metadata cache       ⇄ Remote returns".into(),
        String::new(),
        format!(
            "Small slabs        {capacity} · {slabs} [{}]",
            coverage(observation.slabs_complete())
        ),
        format!(
            "Large ranges       {} [{}]",
            bytes(observation.large().observed_bytes()),
            coverage(observation.large().complete())
        ),
        format!(
            "Local ranges       {} [{}]",
            bytes(observation.local().ranges().observed_bytes()),
            coverage(observation.local().ranges().complete())
        ),
        format!(
            "Metadata cache     {} [{}]",
            bytes(observation.local().metadata().observed_bytes()),
            coverage(observation.local().metadata().complete())
        ),
        format!("Open returns       {} objects", observation.remote().open_objects()),
    ]
}

fn draw_owner(
    terminal: &mut ratatui::Frame<'_>,
    mouse: &MouseRows,
    area: Rect,
    snapshot: &NativeHeapModel,
    owner: &NativeOwner,
    nav: Navigation,
) {
    let title = format!(" Owner {} [{}] ", nav.root - 1, badge(owner));
    if nav.depth == Depth::Root {
        detail(terminal, mouse, area, title, &owner_overview(owner), 0, false);
        return;
    }
    if nav.depth == Depth::Subsystems {
        let [choices, data] = Layout::horizontal([Constraint::Length(22), Constraint::Min(10)]).areas(area);
        list(
            terminal,
            mouse,
            choices,
            (SUBSYSTEMS.len(), |index| Cow::Borrowed(SUBSYSTEMS[index])),
            nav.subsystem,
            ListTarget::NativeSubsystems,
            frame(" Subsystems ".into(), true),
        );
        detail(
            terminal,
            mouse,
            data,
            title,
            &subsystem_lines(owner, nav.subsystem),
            nav.scroll,
            false,
        );
    } else if matches!(nav.depth, Depth::Classes | Depth::Class) {
        draw_classes(terminal, mouse, area, snapshot, owner, nav);
    } else {
        detail(
            terminal,
            mouse,
            area,
            format!("{} / {} · Esc ‹ ", title.trim(), SUBSYSTEMS[nav.subsystem.min(5)]),
            &subsystem_lines(owner, nav.subsystem),
            nav.scroll,
            true,
        );
    }
}

fn draw_classes(
    terminal: &mut ratatui::Frame<'_>,
    mouse: &MouseRows,
    area: Rect,
    _snapshot: &NativeHeapModel,
    owner: &NativeOwner,
    nav: Navigation,
) {
    let Some(observation) = owner.observation() else {
        detail(terminal, mouse, area, " Small classes ".into(), &["Unknown".into()], 0, true);
        return;
    };
    let expanded = area.width >= 64;
    let [choices, data] = if area.width < 40 {
        Layout::vertical([Constraint::Length(5), Constraint::Min(3)]).areas(area)
    } else {
        Layout::horizontal([Constraint::Length(if expanded { 24 } else { 18 }), Constraint::Min(10)]).areas(area)
    };
    let labels = (observation.classes().len(), |index: usize| {
        let class = &observation.classes()[index];
        Cow::Owned(if expanded {
            format!("C{index:02} {} · {}", bytes(class.object_bytes().into()), class.observed_slabs())
        } else {
            format!("C{index:02} {}", bytes(class.object_bytes().into()))
        })
    });
    list(
        terminal,
        mouse,
        choices,
        labels,
        nav.class,
        ListTarget::NativeClasses,
        frame(
            format!(
                " {} [{}] ",
                if expanded { "Classes" } else { "C" },
                coverage(observation.slabs_complete())
            ),
            nav.depth == Depth::Classes,
        ),
    );
    let class = &observation.classes()[nav.class.min(observation.classes().len() - 1)];
    let lines = if class.object_bytes() == 0 {
        vec!["Unknown".into()]
    } else {
        let mut lines = vec![
            format!("Object size        {}", bytes(class.object_bytes().into())),
            format!("Slab size          {}", bytes(class.slab_bytes().into())),
            format!("Slots / slab       {}", class.capacity()),
            format!("Slabs              {}", class.observed_slabs()),
            format!("Available slabs    {}", class.available_slabs()),
            format!("Empty slabs        {}", class.empty_slabs()),
            format!("Fast list          {}", if class.fast_nonempty() { "Ready" } else { "Empty" }),
            format!("Geometry           {} × {}", class.capacity(), bytes(class.object_bytes().into())),
        ];
        lines.extend(slab_geometry(class.slab_bytes(), class.capacity()));
        lines
    };
    detail(
        terminal,
        mouse,
        data,
        format!(" C{} [{}] ", nav.class, badge(owner)),
        &lines,
        nav.scroll,
        nav.depth == Depth::Class,
    );
}

fn slab_geometry(slab_bytes: u64, capacity: u64) -> [String; 3] {
    let label = format!(" Slab {} ", bytes(slab_bytes.into()));
    let slots = format!(" [slot] × {capacity} ");
    let width = label.chars().count().max(slots.chars().count());
    [
        format!("┌{}{}┐", label, "─".repeat(width - label.chars().count())),
        format!("│{slots:width$}│"),
        format!("└{}┘", "─".repeat(width)),
    ]
}

fn range_bar_width(count: u64, maximum: u64) -> usize {
    if maximum == 0 {
        0
    } else {
        (u128::from(count) * 12 / u128::from(maximum)) as usize
    }
}

fn range_bins(ranges: &NativeRanges) -> Vec<String> {
    let maximum = ranges.counts().iter().copied().max().unwrap_or(0);
    ranges
        .counts()
        .iter()
        .enumerate()
        .filter(|(_, count)| **count != 0)
        .map(|(exponent, count)| {
            let filled = range_bar_width(*count, maximum);
            format!("{:>10}  {:>5}  {}", bytes(1_u128 << exponent), count, "█".repeat(filled))
        })
        .collect()
}

fn ranges(title: &str, ranges: &NativeRanges) -> Vec<String> {
    let mut lines = vec![format!(
        "{title}  {} [{}]",
        bytes(ranges.observed_bytes()),
        coverage(ranges.complete())
    )];
    lines.extend(range_bins(ranges));
    lines
}

fn subsystem_lines(owner: &NativeOwner, selected: usize) -> Vec<String> {
    if selected == 5 {
        let mut lines = vec![
            format!("Endpoint           0x{:x}", owner.id()),
            format!("Lease              {}", if owner.leased() { "Active" } else { "Idle" }),
        ];
        if let Some(observation) = owner.observation() {
            lines.push(format!(
                "Last contributor   {}",
                if observation.thread_id() == 0 {
                    "—".into()
                } else {
                    observation.thread_id().to_string()
                }
            ));
        }
        return lines;
    }
    let Some(observation) = owner.observation() else {
        return vec!["Unknown".into()];
    };
    match selected {
        0 => vec![
            format!("Classes            44 [{}]", coverage(observation.slabs_complete())),
            format!(
                "Slabs              {}",
                observation
                    .classes()
                    .iter()
                    .map(|class| u128::from(class.observed_slabs()))
                    .sum::<u128>()
            ),
        ],
        1 => ranges("Large ranges", observation.large()),
        2 => ranges("Local ranges", observation.local().ranges()),
        3 => ranges("Metadata cache", observation.local().metadata()),
        _ => remote_lines(observation),
    }
}

fn remote_lines(observation: &NativeObservation) -> Vec<String> {
    let remote = observation.remote();
    vec![
        "Frontend ──› Open rings ──› Messages ──› Owner inbox".into(),
        format!("Open rings         {}", remote.open_rings()),
        format!("Open objects       {}", remote.open_objects()),
        format!("Message buckets    {}", remote.outgoing_lists()),
        format!("Messages           {} [{}]", remote.messages(), coverage(remote.complete())),
        format!("Message objects    {}", remote.message_objects()),
        format!("Message capacity   {}", bytes(remote.message_bytes().into())),
        format!("Batch budget       {}", remote.budget_remaining()),
        format!(
            "Inbox work         {}",
            if remote.incoming_front() == remote.incoming_back() {
                "Unknown"
            } else {
                "Potential"
            }
        ),
    ]
}

#[cfg(test)]
mod tests {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    use super::*;

    #[test]
    fn gamma_survivor_native_capacity_units_and_rounding_boundaries() {
        use super::bytes;
        for (value, expected) in [
            (0, "0 B"),
            (1023, "1023 B"),
            (1024, "1.00 KiB"),
            (1025, "1.00 KiB"),
            (1536, "1.50 KiB"),
            (1546, "1.51 KiB"),
            (1_048_576, "1.00 MiB"),
            (1_073_741_824, "1.00 GiB"),
            (1_099_511_627_776, "1.00 TiB"),
            (1_125_899_906_842_624, "1.00 PiB"),
            (1_152_921_504_606_846_976, "1.00 EiB"),
            (1_180_591_620_717_411_303_424, "1024.00 EiB"),
        ] {
            assert_eq!(bytes(value), expected, "{value}");
        }
    }

    #[test]
    fn list_formats_only_visible_labels() {
        let mut terminal = Terminal::new(TestBackend::new(30, 8)).unwrap();
        let formatted = std::cell::RefCell::new(Vec::new());
        terminal
            .draw(|frame| {
                list(
                    frame,
                    &MouseRows::default(),
                    frame.area(),
                    (1026, |index| {
                        formatted.borrow_mut().push(index);
                        Cow::Owned(format!("Owner {index}"))
                    }),
                    1000,
                    ListTarget::HeapBuckets,
                    Block::default().borders(Borders::ALL),
                );
            })
            .unwrap();
        assert_eq!(*formatted.borrow(), [995, 996, 997, 998, 999, 1000]);
    }

    #[test]
    fn range_bars_handle_empty_partial_and_maximum_counts_without_overflow() {
        assert_eq!(range_bar_width(0, 0), 0);
        assert_eq!(range_bar_width(0, 100), 0);
        assert_eq!(range_bar_width(50, 100), 6);
        assert_eq!(range_bar_width(u64::MAX, u64::MAX), 12);
        assert_eq!(range_bar_width(u64::MAX / 2, u64::MAX), 5);
    }
}
