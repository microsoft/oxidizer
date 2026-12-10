// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Per-tab keyboard navigation, sorting, and drill-down handlers.

use crossterm::event::{KeyCode, KeyModifiers};

use super::super::data::{CapturedSnapshot, RuntimeTaskSummary};
use super::super::{allocation_ui, cache_ui, grid, io_ui, primitive_ui, runtime_model_ui, table_ui, task_events_model_ui, thread_ui};
use super::HeapViewState;
use super::view_state::{
    AllocationViewState, AllocatorBackend, BusyPeriodSort, CacheFocus, CacheOperationSort, CacheTierSort, CacheViewState, HotspotViewState,
    IoFocus, IoOperationSort, IoResourceSort, IoViewState, PrimitiveFocus, PrimitiveHotspotSort, PrimitiveTypeSort, PrimitiveViewState,
    RuntimeDetailMode, RuntimeSectionFocus, RuntimeTaskRowSort, RuntimeTaskTypeSort, RuntimeViewState, RuntimeWorkerSort,
    RuntimeWorkersFocus, TaskPollSort, ThreadFocus, ThreadListSort, ThreadObjectSort, ThreadOperationSort, ThreadParticipantSort,
    ThreadViewState, advance_selection, cycle,
};

pub(super) fn handle_info_key(code: KeyCode, selected: &mut usize, count: usize) -> bool {
    let last = count.saturating_sub(1);
    match code {
        KeyCode::Up => *selected = selected.saturating_sub(1).min(last),
        KeyCode::Down => *selected = selected.saturating_add(1).min(last),
        KeyCode::PageUp => *selected = selected.saturating_sub(8).min(last),
        KeyCode::PageDown => *selected = selected.saturating_add(8).min(last),
        // #[gamma::skip(assign_value.default, tag = "equivalent", reason = "The selected index is usize and its default is zero.")]
        KeyCode::Home => *selected = 0,
        KeyCode::End => *selected = last,
        _ => return false,
    }
    true
}

pub(super) fn handle_allocation_key(code: KeyCode, view: &mut AllocationViewState, snapshot: Option<&CapturedSnapshot>) -> bool {
    // Grid navigation maps both zero and one row to selection index zero.
    // #[gamma::skip(literal.int_increment, reason = "Changing the empty fallback from zero to one cannot change any grid selection because both have last index zero after saturating_sub.")]
    let total = snapshot.map_or(0, |snapshot| allocation_ui::total(snapshot, view.events));
    if matches!(code, KeyCode::Up | KeyCode::Down | KeyCode::Home | KeyCode::End) {
        grid::navigate(code, &mut view.selected, total);
        view.stack_scroll = 0;
        return true;
    }
    match code {
        KeyCode::PageUp => view.stack_scroll = view.stack_scroll.saturating_sub(1),
        KeyCode::PageDown => view.stack_scroll = view.stack_scroll.saturating_add(1),
        KeyCode::Char('[') => {
            view.sort = view.sort.previous();
            view.reset_position();
        }
        KeyCode::Char(']') => {
            view.sort = view.sort.next();
            view.reset_position();
        }
        KeyCode::Char('r') => {
            view.descending = !view.descending;
            view.reset_position();
        }
        KeyCode::Char('f') => {
            view.stack_filter = view.stack_filter.toggle();
            view.stack_scroll = 0;
        }
        KeyCode::Char('e') => {
            view.events = !view.events;
            view.reset_position();
        }
        _ => return false,
    }
    true
}

pub(super) fn handle_heap_key(code: KeyCode, view: &mut HeapViewState, snapshot: Option<&CapturedSnapshot>, scroll_limit: usize) -> bool {
    view.backend = view.backend(snapshot);
    if code == KeyCode::Char('b') && snapshot.is_some_and(|capture| capture.native_heaps().is_some() && capture.mimalloc_heaps().is_some())
    {
        view.backend = match view.backend {
            AllocatorBackend::Snmalloc => AllocatorBackend::Mimalloc,
            AllocatorBackend::Mimalloc => AllocatorBackend::Snmalloc,
        };
        return true;
    }
    if view.backend == AllocatorBackend::Mimalloc
        && let Some(state) = snapshot.and_then(CapturedSnapshot::mimalloc_heaps)
    {
        view.mimalloc.scroll = view.mimalloc.scroll.min(scroll_limit);
        return view.mimalloc.key(code, Some(state));
    }
    view.native.scroll = view.native.scroll.min(scroll_limit);
    if let Some(native) = snapshot.and_then(CapturedSnapshot::native_heaps) {
        return view.native.key(code, Some(native));
    }
    view.native.key(code, None)
}

fn navigate_primitive(code: KeyCode, view: &mut PrimitiveViewState, total: usize) {
    match view.focus {
        PrimitiveFocus::Types => {
            grid::navigate(code, &mut view.primitive_selected, total);
            view.reset_operations();
        }
        PrimitiveFocus::Operations => {
            grid::navigate(code, &mut view.operation_selected, total);
            view.reset_hotspots();
        }
        PrimitiveFocus::Hotspots => {
            grid::navigate(code, &mut view.hotspot_selected, total);
            view.stack_scroll = 0;
        }
    }
}

pub(super) fn handle_primitive_key(code: KeyCode, view: &mut PrimitiveViewState, snapshot: Option<&CapturedSnapshot>) -> bool {
    match code {
        KeyCode::Up | KeyCode::Down | KeyCode::Home | KeyCode::End => {
            // Grid navigation maps both zero and one row to selection index zero.
            // #[gamma::skip(literal.int_increment, reason = "Changing the empty fallback from zero to one cannot change any grid selection because both have last index zero after saturating_sub.")]
            let total = snapshot.map_or(0, |snapshot| primitive_ui::total(snapshot, *view));
            // #[gamma::skip(call_result.default, tag = "equivalent", reason = "navigate_primitive returns unit; replacing only its result with Default preserves every selection and reset side effect.")]
            navigate_primitive(code, view, total);
        }
        KeyCode::Enter => {
            view.focus = match view.focus {
                PrimitiveFocus::Types => PrimitiveFocus::Operations,
                PrimitiveFocus::Operations | PrimitiveFocus::Hotspots => PrimitiveFocus::Hotspots,
            };
        }
        KeyCode::Backspace => {
            view.focus = match view.focus {
                PrimitiveFocus::Types => return false,
                PrimitiveFocus::Operations => PrimitiveFocus::Types,
                PrimitiveFocus::Hotspots => PrimitiveFocus::Operations,
            };
        }
        KeyCode::PageUp => view.stack_scroll = view.stack_scroll.saturating_sub(1),
        KeyCode::PageDown => view.stack_scroll = view.stack_scroll.saturating_add(1),
        KeyCode::Char('[' | ']') => {
            let forward = code == KeyCode::Char(']');
            match view.focus {
                PrimitiveFocus::Types => {
                    view.type_sort = cycle(
                        view.type_sort,
                        &[
                            PrimitiveTypeSort::Type,
                            PrimitiveTypeSort::Events,
                            PrimitiveTypeSort::Objects,
                            PrimitiveTypeSort::Contentions,
                        ],
                        forward,
                    );
                    view.primitive_selected = 0;
                    view.reset_operations();
                }
                PrimitiveFocus::Operations => {
                    view.sort = if forward { view.sort.next() } else { view.sort.previous() };
                    view.reset_operations();
                }
                PrimitiveFocus::Hotspots => {
                    view.hotspot_sort = cycle(
                        view.hotspot_sort,
                        &[PrimitiveHotspotSort::Events, PrimitiveHotspotSort::Location],
                        // A two-element cycle has the same next and previous value.
                        // #[gamma::skip(bool_expr.negate, reason = "Primitive hotspot sorting has exactly two values, so reversing the cycle direction selects the same other value.")]
                        forward,
                    );
                    view.reset_hotspots();
                }
            }
        }
        KeyCode::Char('r') => match view.focus {
            PrimitiveFocus::Types => {
                view.type_descending = !view.type_descending;
                view.primitive_selected = 0;
                view.reset_operations();
            }
            PrimitiveFocus::Operations => {
                view.descending = !view.descending;
                view.reset_operations();
            }
            PrimitiveFocus::Hotspots => {
                view.hotspot_descending = !view.hotspot_descending;
                view.reset_hotspots();
            }
        },
        KeyCode::Char('f') => {
            view.stack_filter = view.stack_filter.toggle();
            view.stack_scroll = 0;
        }
        _ => return false,
    }
    true
}

pub(super) fn handle_thread_key(code: KeyCode, view: &mut ThreadViewState, snapshot: Option<&CapturedSnapshot>) -> bool {
    // Grid navigation maps both zero and one row to selection index zero.
    // #[gamma::skip(literal.int_increment, reason = "Changing the empty fallback from zero to one cannot change any grid selection because both have last index zero after saturating_sub.")]
    let count = snapshot.map_or(0, |snapshot| thread_ui::total(snapshot, view.focus));
    match code {
        KeyCode::Enter => {
            view.focus = match view.focus {
                ThreadFocus::Threads => ThreadFocus::Operations,
                ThreadFocus::Operations => ThreadFocus::Participants,
                ThreadFocus::Participants | ThreadFocus::Objects => ThreadFocus::Objects,
            };
        }
        KeyCode::Backspace => {
            view.focus = match view.focus {
                ThreadFocus::Threads => return false,
                ThreadFocus::Operations => ThreadFocus::Threads,
                ThreadFocus::Participants => ThreadFocus::Operations,
                ThreadFocus::Objects => ThreadFocus::Participants,
            };
        }
        KeyCode::PageUp => view.stack_scroll = view.stack_scroll.saturating_sub(1),
        KeyCode::PageDown => view.stack_scroll = view.stack_scroll.saturating_add(1),
        KeyCode::Up | KeyCode::Down | KeyCode::Home | KeyCode::End => {
            let selected = match view.focus {
                ThreadFocus::Threads => &mut view.thread_selected,
                ThreadFocus::Operations => &mut view.operation_selected,
                ThreadFocus::Participants => &mut view.participant_selected,
                ThreadFocus::Objects => &mut view.object_selected,
            };
            grid::navigate(code, selected, count);
            match view.focus {
                ThreadFocus::Threads => view.reset_operation(),
                ThreadFocus::Operations => view.reset_participant(),
                ThreadFocus::Participants => view.reset_object(),
                ThreadFocus::Objects => view.stack_scroll = 0,
            }
        }
        KeyCode::Char('f') => {
            view.stack_filter = view.stack_filter.toggle();
            view.stack_scroll = 0;
        }
        KeyCode::Char('[' | ']') => {
            // #[gamma::skip(call_result.default, tag = "equivalent", reason = "cycle_thread_sort returns unit; replacing only its result with Default preserves every sort and selection mutation.")]
            cycle_thread_sort(view, code == KeyCode::Char(']'));
        }
        KeyCode::Char('r') => {
            match view.focus {
                ThreadFocus::Threads => view.thread_descending = !view.thread_descending,
                ThreadFocus::Operations => view.operation_descending = !view.operation_descending,
                ThreadFocus::Participants => view.participant_descending = !view.participant_descending,
                ThreadFocus::Objects => view.object_descending = !view.object_descending,
            }
            match view.focus {
                ThreadFocus::Threads => {
                    view.thread_selected = 0;
                    view.reset_operation();
                }
                ThreadFocus::Operations => view.reset_operation(),
                ThreadFocus::Participants => view.reset_participant(),
                ThreadFocus::Objects => view.reset_object(),
            }
        }
        _ => return false,
    }
    true
}

fn cycle_thread_sort(view: &mut ThreadViewState, forward: bool) {
    match view.focus {
        ThreadFocus::Threads => {
            view.thread_sort = cycle(
                view.thread_sort,
                &[
                    ThreadListSort::Id,
                    ThreadListSort::Name,
                    ThreadListSort::Retained,
                    ThreadListSort::Overwritten,
                ],
                forward,
            );
            view.thread_selected = 0;
            view.reset_operation();
        }
        ThreadFocus::Operations => {
            view.operation_sort = cycle(
                view.operation_sort,
                &[
                    ThreadOperationSort::Operation,
                    ThreadOperationSort::Events,
                    ThreadOperationSort::Objects,
                    ThreadOperationSort::Threads,
                ],
                forward,
            );
            view.reset_operation();
        }
        ThreadFocus::Participants => {
            view.participant_sort = cycle(
                view.participant_sort,
                &[
                    ThreadParticipantSort::Id,
                    ThreadParticipantSort::Name,
                    ThreadParticipantSort::Objects,
                    ThreadParticipantSort::Events,
                ],
                forward,
            );
            view.reset_participant();
        }
        ThreadFocus::Objects => {
            view.object_sort = cycle(
                view.object_sort,
                &[
                    ThreadObjectSort::Object,
                    ThreadObjectSort::Own,
                    ThreadObjectSort::Related,
                    ThreadObjectSort::Total,
                ],
                forward,
            );
            view.reset_object();
        }
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "one key dispatcher keeps dependent runtime selections and drilldown resets atomic"
)]
pub(super) fn handle_runtime_key(code: KeyCode, view: &mut RuntimeViewState, snapshot: Option<&CapturedSnapshot>) -> bool {
    // Runtime selection maps both zero and one runtime to index zero.
    // #[gamma::skip(literal.int_increment, reason = "Changing the empty fallback from zero to one cannot enable runtime cycling because the guard still requires more than one runtime.")]
    let runtime_count = snapshot.map_or(0, runtime_model_ui::runtime_count);
    // Grid navigation maps both zero and one row to selection index zero.
    // #[gamma::skip(literal.int_increment, reason = "Changing the empty fallback from zero to one cannot change any selection because both have last index zero after saturating_sub.")]
    let count = snapshot.map_or(0, |snapshot| runtime_model_ui::total(snapshot, *view, view.section));
    match code {
        KeyCode::Char('[') if runtime_count > 1 => {
            view.runtime_selected = view.runtime_selected.saturating_sub(1);
            reset_runtime_selections(view);
        }
        KeyCode::Char(']') if runtime_count > 1 => {
            view.runtime_selected = advance_selection(view.runtime_selected, runtime_count);
            reset_runtime_selections(view);
        }
        KeyCode::Char('{' | '}') => {
            // #[gamma::skip(call_result.default, tag = "equivalent", reason = "cycle_runtime_sort returns unit; replacing only its result with Default preserves every sort and selection mutation.")]
            cycle_runtime_sort(view, code == KeyCode::Char('}'));
        }
        KeyCode::Char('r') => {
            // #[gamma::skip(call_result.default, tag = "equivalent", reason = "toggle_runtime_sort_direction returns unit; replacing only its result with Default preserves every direction and selection mutation.")]
            toggle_runtime_sort_direction(view);
        }
        KeyCode::Char('a') => {
            view.focus = RuntimeWorkersFocus::Asynchronous;
            reset_runtime_group_selection(view);
        }
        KeyCode::Char('b') => {
            view.focus = RuntimeWorkersFocus::Blocking;
            reset_runtime_group_selection(view);
        }
        KeyCode::Enter => {
            view.activity_scroll = 0;
            view.section = match view.section {
                RuntimeSectionFocus::Workers => RuntimeSectionFocus::TaskTypes,
                RuntimeSectionFocus::TaskTypes => {
                    view.task_selected = 0;
                    view.selected_poll = None;
                    view.group_selected_explicitly = count != 0;
                    view.task_selected_explicitly = false;
                    view.detail_mode = RuntimeDetailMode::Group;
                    RuntimeSectionFocus::GroupTasks
                }
                RuntimeSectionFocus::GroupTasks => {
                    if count == 0 {
                        return true;
                    }
                    view.task_selected_explicitly = true;
                    view.selected_poll = None;
                    view.detail_mode = RuntimeDetailMode::Task;
                    RuntimeSectionFocus::GroupTasks
                }
            };
        }
        KeyCode::Backspace => {
            view.section = match view.section {
                RuntimeSectionFocus::Workers => return false,
                RuntimeSectionFocus::TaskTypes => RuntimeSectionFocus::Workers,
                RuntimeSectionFocus::GroupTasks => RuntimeSectionFocus::TaskTypes,
            };
        }
        KeyCode::Up => {
            view.activity_scroll = 0;
            let group_tasks = view.section == RuntimeSectionFocus::GroupTasks;
            {
                let selected = runtime_selection(view);
                *selected = selected.saturating_sub(1);
            }
            if group_tasks && count != 0 {
                view.task_selected_explicitly = true;
                view.selected_poll = None;
                view.detail_mode = RuntimeDetailMode::Task;
                view.events.reset();
            } else if view.section == RuntimeSectionFocus::TaskTypes {
                view.group_selected_explicitly = count != 0;
                view.task_selected_explicitly = false;
                view.detail_mode = RuntimeDetailMode::Group;
            } else if view.section == RuntimeSectionFocus::Workers {
                reset_runtime_group_selection(view);
            }
        }
        KeyCode::Down => {
            view.activity_scroll = 0;
            let group_tasks = view.section == RuntimeSectionFocus::GroupTasks;
            {
                let selected = runtime_selection(view);
                *selected = advance_selection(*selected, count);
            }
            if group_tasks && count != 0 {
                view.task_selected_explicitly = true;
                view.selected_poll = None;
                view.detail_mode = RuntimeDetailMode::Task;
                view.events.reset();
            } else if view.section == RuntimeSectionFocus::TaskTypes {
                view.group_selected_explicitly = count != 0;
                view.task_selected_explicitly = false;
                view.detail_mode = RuntimeDetailMode::Group;
            } else if view.section == RuntimeSectionFocus::Workers {
                reset_runtime_group_selection(view);
            }
        }
        KeyCode::Home => {
            view.activity_scroll = 0;
            *runtime_selection(view) = 0;
            if view.section == RuntimeSectionFocus::GroupTasks && count != 0 {
                view.task_selected_explicitly = true;
                view.selected_poll = None;
                view.detail_mode = RuntimeDetailMode::Task;
                view.events.reset();
            } else if view.section == RuntimeSectionFocus::TaskTypes {
                view.group_selected_explicitly = count != 0;
                view.task_selected_explicitly = false;
                view.detail_mode = RuntimeDetailMode::Group;
            } else if view.section == RuntimeSectionFocus::Workers {
                reset_runtime_group_selection(view);
            }
        }
        KeyCode::End => {
            view.activity_scroll = 0;
            *runtime_selection(view) = count.saturating_sub(1);
            if view.section == RuntimeSectionFocus::GroupTasks && count != 0 {
                view.task_selected_explicitly = true;
                view.selected_poll = None;
                view.detail_mode = RuntimeDetailMode::Task;
                view.events.reset();
            } else if view.section == RuntimeSectionFocus::TaskTypes {
                view.group_selected_explicitly = count != 0;
                view.task_selected_explicitly = false;
                view.detail_mode = RuntimeDetailMode::Group;
            } else if view.section == RuntimeSectionFocus::Workers {
                reset_runtime_group_selection(view);
            }
        }
        KeyCode::PageUp => view.activity_scroll = view.activity_scroll.saturating_sub(5),
        KeyCode::PageDown => view.activity_scroll = view.activity_scroll.saturating_add(5).min(usize::from(u16::MAX)),
        KeyCode::Char('t') if view.detail_mode != RuntimeDetailMode::Task && view.focus == RuntimeWorkersFocus::Blocking => {
            view.group_histogram = view.group_histogram.toggle();
        }
        _ => return false,
    }
    true
}

pub(super) fn reset_runtime_selections(view: &mut RuntimeViewState) {
    view.section = RuntimeSectionFocus::Workers;
    view.asynchronous_selected = 0;
    view.blocking_selected = 0;
    view.asynchronous_task_selected = 0;
    view.blocking_task_selected = 0;
    view.group_selected_explicitly = false;
    view.task_selected = 0;
    view.task_selected_explicitly = false;
    view.busy_period_selected = 0;
    view.cycle_selected = 0;
    view.selected_poll = None;
    view.activity_scroll = 0;
    view.events.reset();
}

pub(in super::super) fn reset_runtime_group_selection(view: &mut RuntimeViewState) {
    view.asynchronous_task_selected = 0;
    view.blocking_task_selected = 0;
    view.group_selected_explicitly = false;
    view.task_selected = 0;
    view.task_selected_explicitly = false;
    view.busy_period_selected = 0;
    view.cycle_selected = 0;
    view.selected_poll = None;
    view.detail_mode = RuntimeDetailMode::Group;
    view.events.reset();
}

pub(super) fn runtime_selection(view: &mut RuntimeViewState) -> &mut usize {
    match (view.focus, view.section) {
        (RuntimeWorkersFocus::Asynchronous, RuntimeSectionFocus::Workers) => &mut view.asynchronous_selected,
        (RuntimeWorkersFocus::Blocking, RuntimeSectionFocus::Workers) => &mut view.blocking_selected,
        (RuntimeWorkersFocus::Asynchronous, RuntimeSectionFocus::TaskTypes) => &mut view.asynchronous_task_selected,
        (RuntimeWorkersFocus::Blocking, RuntimeSectionFocus::TaskTypes) => &mut view.blocking_task_selected,
        (_, RuntimeSectionFocus::GroupTasks) => &mut view.task_selected,
    }
}

const ASYNC_WORKER_SORTS: &[RuntimeWorkerSort] = &[
    RuntimeWorkerSort::ThreadId,
    RuntimeWorkerSort::State,
    RuntimeWorkerSort::Tasks,
    RuntimeWorkerSort::Polls,
    RuntimeWorkerSort::Parks,
    RuntimeWorkerSort::Unparks,
    RuntimeWorkerSort::MedianPoll,
    RuntimeWorkerSort::MaxPoll,
    RuntimeWorkerSort::AveragePollDelay,
    RuntimeWorkerSort::MaximumPollDelay,
];

const BLOCKING_WORKER_SORTS: &[RuntimeWorkerSort] = &[
    RuntimeWorkerSort::ThreadId,
    RuntimeWorkerSort::State,
    RuntimeWorkerSort::Runs,
    RuntimeWorkerSort::Succeeded,
    RuntimeWorkerSort::Canceled,
    RuntimeWorkerSort::Panicked,
    RuntimeWorkerSort::Parks,
    RuntimeWorkerSort::Unparks,
    RuntimeWorkerSort::AverageQueue,
    RuntimeWorkerSort::MaximumQueue,
    RuntimeWorkerSort::AverageExecution,
    RuntimeWorkerSort::MaximumExecution,
];

const ASYNC_TASK_SORTS: &[RuntimeTaskRowSort] = &[
    RuntimeTaskRowSort::Task,
    RuntimeTaskRowSort::State,
    RuntimeTaskRowSort::Operations,
    RuntimeTaskRowSort::Polls,
    RuntimeTaskRowSort::MaximumPoll,
];

const BLOCKING_TASK_SORTS: &[RuntimeTaskRowSort] = &[
    RuntimeTaskRowSort::Task,
    RuntimeTaskRowSort::State,
    RuntimeTaskRowSort::Operations,
    RuntimeTaskRowSort::Queue,
    RuntimeTaskRowSort::Execution,
];

fn cycle_from_visible<T: Copy + Eq>(current: T, values: &[T], forward: bool) -> T {
    if values.contains(&current) {
        cycle(current, values, forward)
    } else if forward {
        values[0]
    } else {
        values[values.len() - 1]
    }
}

fn reset_after_runtime_sort(view: &mut RuntimeViewState) {
    *runtime_selection(view) = 0;
    view.activity_scroll = 0;
    match view.section {
        RuntimeSectionFocus::Workers => reset_runtime_group_selection(view),
        RuntimeSectionFocus::TaskTypes => {
            view.task_selected = 0;
            view.task_selected_explicitly = false;
            view.selected_poll = None;
            view.events.reset();
        }
        RuntimeSectionFocus::GroupTasks => {
            view.task_selected_explicitly = false;
            view.selected_poll = None;
            view.events.reset();
        }
    }
}

fn cycle_runtime_sort(view: &mut RuntimeViewState, forward: bool) {
    match view.section {
        RuntimeSectionFocus::Workers => {
            if view.focus == RuntimeWorkersFocus::Asynchronous {
                view.asynchronous_worker_sort = cycle_from_visible(view.asynchronous_worker_sort, ASYNC_WORKER_SORTS, forward);
            } else {
                view.blocking_worker_sort = cycle_from_visible(view.blocking_worker_sort, BLOCKING_WORKER_SORTS, forward);
            }
        }
        RuntimeSectionFocus::TaskTypes => {
            view.task_type_sort = cycle(
                view.task_type_sort,
                &[
                    RuntimeTaskTypeSort::Location,
                    RuntimeTaskTypeSort::BodySize,
                    RuntimeTaskTypeSort::Total,
                    RuntimeTaskTypeSort::Live,
                    RuntimeTaskTypeSort::PollsOrRuns,
                    RuntimeTaskTypeSort::AverageReadyOrQueue,
                    RuntimeTaskTypeSort::MaximumReadyOrQueue,
                    RuntimeTaskTypeSort::AverageDuration,
                    RuntimeTaskTypeSort::MaximumDuration,
                ],
                forward,
            );
        }
        RuntimeSectionFocus::GroupTasks => {
            let sorts = if view.focus == RuntimeWorkersFocus::Blocking {
                BLOCKING_TASK_SORTS
            } else {
                ASYNC_TASK_SORTS
            };
            view.task_sort = cycle_from_visible(view.task_sort, sorts, forward);
        }
    }
    reset_after_runtime_sort(view);
}

fn toggle_runtime_sort_direction(view: &mut RuntimeViewState) {
    match view.section {
        RuntimeSectionFocus::Workers if view.focus == RuntimeWorkersFocus::Asynchronous => {
            view.asynchronous_worker_descending = !view.asynchronous_worker_descending;
        }
        RuntimeSectionFocus::Workers => {
            view.blocking_worker_descending = !view.blocking_worker_descending;
        }
        RuntimeSectionFocus::TaskTypes => {
            view.task_type_sort_descending = !view.task_type_sort_descending;
        }
        RuntimeSectionFocus::GroupTasks => {
            view.task_sort_descending = !view.task_sort_descending;
        }
    }
    reset_after_runtime_sort(view);
}

pub(in super::super) fn sorted_task_poll_orders(task: &RuntimeTaskSummary, view: RuntimeViewState) -> Vec<usize> {
    let mut polls = task.metrics.poll_executions.iter().enumerate().collect::<Vec<_>>();
    polls.sort_unstable_by(|(left_order, left), (right_order, right)| {
        let ordering = match view.poll_sort {
            TaskPollSort::Order => left_order.cmp(right_order),
            TaskPollSort::Duration => left
                .interval
                .end
                .saturating_sub(left.interval.start)
                .cmp(&right.interval.end.saturating_sub(right.interval.start)),
            TaskPollSort::PollDelay => table_ui::compare_optional(left.poll_delay, right.poll_delay),
        };
        table_ui::directed(ordering, view.poll_descending).then_with(|| left_order.cmp(right_order))
    });
    polls.into_iter().map(|(order, _)| order).collect()
}

#[cfg(test)]
pub(super) fn compare_poll_delays(left: Option<std::time::Duration>, right: Option<std::time::Duration>) -> std::cmp::Ordering {
    table_ui::compare_optional(left, right)
}

pub(super) fn handle_runtime_task_key(
    code: KeyCode,
    modifiers: KeyModifiers,
    view: &mut RuntimeViewState,
    snapshot: Option<&CapturedSnapshot>,
) -> bool {
    if matches!(view.detail_mode, RuntimeDetailMode::Worker | RuntimeDetailMode::WorkerCycles) {
        return handle_runtime_worker_detail_key(code, view, snapshot);
    }
    if code == KeyCode::Char('g') && view.group_selected_explicitly {
        view.detail_mode = RuntimeDetailMode::Group;
        if view.focus == RuntimeWorkersFocus::Blocking {
            view.group_histogram = view.group_histogram.toggle();
        }
        view.activity_scroll = 0;
        return true;
    }
    if view.detail_mode == RuntimeDetailMode::Events {
        if code == KeyCode::Backspace {
            view.detail_mode = RuntimeDetailMode::Polls;
            return true;
        }
        return snapshot.is_some_and(|snapshot| task_events_model_ui::handle_key(code, modifiers, &mut view.events, snapshot));
    }
    // Group scrolling does not need task details or formatted event histories.
    // In Group mode, every path except `e` ignores the task value; skipping this lookup changes only unused work.
    // #[gamma::skip(cond.always_false, reason = "For Group keys other than e, all later task-dependent branches are bypassed and the task value is unused; e already makes this predicate false.")]
    let task = if view.detail_mode == RuntimeDetailMode::Group && code != KeyCode::Char('e') {
        None
    } else {
        snapshot.and_then(|snapshot| runtime_model_ui::detail_task(snapshot, *view))
    };
    let task = task.as_ref().map(|detail| &detail.task);
    if view.detail_mode == RuntimeDetailMode::Group && !view.group_selected_explicitly {
        return false;
    }
    if view.detail_mode == RuntimeDetailMode::Polls
        && let Some(task) = task
        && handle_task_polls_key(code, view, task)
    {
        return true;
    }
    if task.is_none() && view.detail_mode != RuntimeDetailMode::Group {
        return false;
    }
    if view.detail_mode == RuntimeDetailMode::Task
        && matches!(code, KeyCode::Enter | KeyCode::Down)
        && let Some(task) = task
        && handle_task_polls_key(KeyCode::Home, view, task)
    {
        view.detail_mode = RuntimeDetailMode::Polls;
        return true;
    }
    match code {
        KeyCode::Char('t') if view.detail_mode == RuntimeDetailMode::Group && view.focus == RuntimeWorkersFocus::Blocking => {
            view.group_histogram = view.group_histogram.toggle();
        }
        KeyCode::Char('e') | KeyCode::Enter if task.is_some_and(|task| view.selected_poll(task.runtime_id, task.task_id).is_some()) => {
            view.detail_mode = RuntimeDetailMode::Events;
            view.events.reset();
        }
        KeyCode::Left => view.activity_scroll = view.activity_scroll.saturating_sub(1),
        KeyCode::Right => view.activity_scroll = view.activity_scroll.saturating_add(1).min(usize::from(u16::MAX)),
        KeyCode::PageUp => view.activity_scroll = view.activity_scroll.saturating_sub(5),
        KeyCode::PageDown => view.activity_scroll = view.activity_scroll.saturating_add(5).min(usize::from(u16::MAX)),
        _ => return false,
    }
    true
}

pub(super) fn handle_task_polls_key(code: KeyCode, view: &mut RuntimeViewState, task: &RuntimeTaskSummary) -> bool {
    if code == KeyCode::Backspace {
        view.selected_poll = None;
        view.detail_mode = RuntimeDetailMode::Task;
        view.events.reset();
        return true;
    }
    let orders = sorted_task_poll_orders(task, *view);
    if orders.is_empty() {
        return false;
    }
    if matches!(code, KeyCode::Char('[' | ']')) {
        view.poll_sort = cycle(
            view.poll_sort,
            &[TaskPollSort::Order, TaskPollSort::Duration, TaskPollSort::PollDelay],
            code == KeyCode::Char(']'),
        );
        view.poll_descending = false;
        view.selected_poll = None;
        view.events.reset();
        return true;
    }
    if code == KeyCode::Char('r') {
        view.poll_descending = !view.poll_descending;
        view.selected_poll = None;
        view.events.reset();
        return true;
    }
    let selected = view
        .selected_poll(task.runtime_id, task.task_id)
        .and_then(|selected| orders.iter().position(|order| *order == selected));
    let position = match code {
        KeyCode::Up => selected.unwrap_or(0).saturating_sub(1),
        KeyCode::Down => selected.map_or(0, |selected| advance_selection(selected, orders.len())),
        // Both zero and one saturate to zero after subtracting the multi-row page size.
        // #[gamma::skip(literal.int_increment, reason = "PAGE_SIZE is greater than one, so changing the None fallback from zero to one still saturates to position zero.")]
        KeyCode::PageUp => selected.unwrap_or(0).saturating_sub(grid::PAGE_SIZE),
        KeyCode::PageDown => selected.unwrap_or(0).saturating_add(grid::PAGE_SIZE).min(orders.len() - 1),
        KeyCode::Home => 0,
        KeyCode::End => orders.len() - 1,
        _ => return false,
    };
    view.selected_poll = Some((task.runtime_id, task.task_id, orders[position]));
    view.events.reset();
    true
}

pub(in super::super) fn sorted_busy_period_indices(
    periods: &[seismograph_model::runtime::BusyPeriod],
    view: RuntimeViewState,
) -> Vec<usize> {
    let mut indices = (0..periods.len()).collect::<Vec<_>>();
    indices.sort_unstable_by(|&left_index, &right_index| {
        let left = &periods[left_index];
        let right = &periods[right_index];
        let ordering = match view.busy_period_sort {
            BusyPeriodSort::Order => table_ui::directed(left_index.cmp(&right_index), view.busy_period_descending),
            BusyPeriodSort::Duration => compare_optional_duration(left.duration(), right.duration(), view.busy_period_descending),
            BusyPeriodSort::Cycles => table_ui::directed(left.summary().cycles.cmp(&right.summary().cycles), view.busy_period_descending),
            BusyPeriodSort::AverageCycle => compare_optional_duration(
                left.summary().duration.mean,
                right.summary().duration.mean,
                view.busy_period_descending,
            ),
            BusyPeriodSort::NewTasks => table_ui::directed(
                left.summary().new_tasks.total.cmp(&right.summary().new_tasks.total),
                view.busy_period_descending,
            ),
            BusyPeriodSort::WokenTasks => table_ui::directed(
                left.summary().woken_tasks.total.cmp(&right.summary().woken_tasks.total),
                view.busy_period_descending,
            ),
        };
        ordering.then_with(|| left_index.cmp(&right_index))
    });
    indices
}

pub(super) fn compare_optional_duration(
    left: Option<std::time::Duration>,
    right: Option<std::time::Duration>,
    descending: bool,
) -> std::cmp::Ordering {
    match (left, right) {
        (Some(left), Some(right)) => table_ui::directed(left.cmp(&right), descending),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    }
}

pub(super) fn selected_period_index(order: &[usize], selected: usize) -> Option<usize> {
    (!order.is_empty()).then(|| order[selected.min(order.len() - 1)])
}

fn handle_runtime_worker_detail_key(code: KeyCode, view: &mut RuntimeViewState, snapshot: Option<&CapturedSnapshot>) -> bool {
    let Some((_, worker, _)) = snapshot.and_then(|snapshot| runtime_model_ui::selected_async_worker(snapshot, *view)) else {
        return false;
    };
    let periods = worker.busy_periods();
    let order = sorted_busy_period_indices(periods, *view);
    if view.detail_mode == RuntimeDetailMode::WorkerCycles {
        if code == KeyCode::Backspace {
            view.detail_mode = RuntimeDetailMode::Worker;
            return true;
        }
        let Some(period_index) = selected_period_index(&order, view.busy_period_selected) else {
            return false;
        };
        return grid::navigate(code, &mut view.cycle_selected, periods[period_index].cycles().len());
    }
    if matches!(code, KeyCode::Char('[' | ']')) {
        view.busy_period_sort = cycle(
            view.busy_period_sort,
            &[
                BusyPeriodSort::Order,
                BusyPeriodSort::Duration,
                BusyPeriodSort::Cycles,
                BusyPeriodSort::AverageCycle,
                BusyPeriodSort::NewTasks,
                BusyPeriodSort::WokenTasks,
            ],
            code == KeyCode::Char(']'),
        );
        view.busy_period_descending = view.busy_period_sort != BusyPeriodSort::Order;
        view.busy_period_selected = 0;
        view.cycle_selected = 0;
        return true;
    }
    if code == KeyCode::Char('r') {
        view.busy_period_descending = !view.busy_period_descending;
        view.busy_period_selected = 0;
        view.cycle_selected = 0;
        return true;
    }
    if grid::navigate(code, &mut view.busy_period_selected, order.len()) {
        view.cycle_selected = 0;
        return true;
    }
    if code == KeyCode::Enter
        && let Some(period_index) = selected_period_index(&order, view.busy_period_selected)
        && !periods[period_index].cycles().is_empty()
    {
        view.detail_mode = RuntimeDetailMode::WorkerCycles;
        view.cycle_selected = 0;
        return true;
    }
    false
}

pub(super) fn handle_io_key(code: KeyCode, view: &mut IoViewState, snapshot: Option<&CapturedSnapshot>) -> bool {
    let selected = match view.focus {
        IoFocus::Resources => &mut view.resource_selected,
        IoFocus::Operations => &mut view.operation_selected,
    };
    // Grid navigation maps both zero and one row to selection index zero.
    // #[gamma::skip(literal.int_increment, reason = "Changing the empty fallback from zero to one cannot change any grid selection because both have last index zero after saturating_sub.")]
    let count = snapshot.map_or(0, |snapshot| io_ui::total(snapshot, view.focus));
    if grid::navigate(code, selected, count) {
        if view.focus == IoFocus::Resources {
            view.operation_selected = 0;
        }
        return true;
    }
    match code {
        KeyCode::Enter => view.focus = IoFocus::Operations,
        KeyCode::Backspace => {
            if view.focus == IoFocus::Resources {
                return false;
            }
            view.focus = IoFocus::Resources;
        }
        KeyCode::Char('[' | ']') => {
            let forward = code == KeyCode::Char(']');
            match view.focus {
                IoFocus::Resources => {
                    view.resource_sort = cycle(
                        view.resource_sort,
                        &[
                            IoResourceSort::Resource,
                            IoResourceSort::Kind,
                            IoResourceSort::Reads,
                            IoResourceSort::Writes,
                            IoResourceSort::Requested,
                            IoResourceSort::Completed,
                            IoResourceSort::Errors,
                        ],
                        forward,
                    );
                    view.resource_selected = 0;
                    view.operation_selected = 0;
                }
                IoFocus::Operations => {
                    view.operation_sort = cycle(
                        view.operation_sort,
                        &[
                            IoOperationSort::Operation,
                            IoOperationSort::Type,
                            IoOperationSort::Outcome,
                            IoOperationSort::Thread,
                            IoOperationSort::Requested,
                            IoOperationSort::Completed,
                            IoOperationSort::Duration,
                        ],
                        forward,
                    );
                    view.operation_selected = 0;
                }
            }
        }
        KeyCode::Char('r') => match view.focus {
            IoFocus::Resources => {
                view.resource_descending = !view.resource_descending;
                view.resource_selected = 0;
                view.operation_selected = 0;
            }
            IoFocus::Operations => {
                view.operation_descending = !view.operation_descending;
                view.operation_selected = 0;
            }
        },
        _ => return false,
    }
    true
}

pub(super) fn handle_cache_key(code: KeyCode, view: &mut CacheViewState, snapshot: Option<&CapturedSnapshot>) -> bool {
    let selected = match view.focus {
        CacheFocus::Tiers => &mut view.tier_selected,
        CacheFocus::Operations => &mut view.operation_selected,
    };
    // Grid navigation maps both zero and one row to selection index zero.
    // #[gamma::skip(literal.int_increment, reason = "Changing the empty fallback from zero to one cannot change any grid selection because both have last index zero after saturating_sub.")]
    let count = snapshot.map_or(0, |snapshot| cache_ui::total(snapshot, view.focus));
    if grid::navigate(code, selected, count) {
        if view.focus == CacheFocus::Tiers {
            view.operation_selected = 0;
        }
        return true;
    }
    match code {
        KeyCode::Enter => view.focus = CacheFocus::Operations,
        KeyCode::Backspace => {
            if view.focus == CacheFocus::Tiers {
                return false;
            }
            view.focus = CacheFocus::Tiers;
        }
        KeyCode::Char('[' | ']') => {
            let forward = code == KeyCode::Char(']');
            match view.focus {
                CacheFocus::Tiers => {
                    view.tier_sort = cycle(
                        view.tier_sort,
                        &[
                            CacheTierSort::Identity,
                            CacheTierSort::Role,
                            CacheTierSort::Events,
                            CacheTierSort::Hits,
                            CacheTierSort::Misses,
                            CacheTierSort::Errors,
                            CacheTierSort::HitRate,
                        ],
                        forward,
                    );
                    view.tier_selected = 0;
                    view.operation_selected = 0;
                }
                CacheFocus::Operations => {
                    view.operation_sort = cycle(
                        view.operation_sort,
                        &[CacheOperationSort::Outcome, CacheOperationSort::Events],
                        // A two-element cycle has the same next and previous value.
                        // #[gamma::skip(bool_expr.negate, reason = "Cache outcome sorting has exactly two values, so reversing the cycle direction selects the same other value.")]
                        forward,
                    );
                    view.operation_selected = 0;
                }
            }
        }
        KeyCode::Char('r') => match view.focus {
            CacheFocus::Tiers => {
                view.tier_descending = !view.tier_descending;
                view.tier_selected = 0;
                view.operation_selected = 0;
            }
            CacheFocus::Operations => {
                view.operation_descending = !view.operation_descending;
                view.operation_selected = 0;
            }
        },
        _ => return false,
    }
    true
}

pub(super) fn handle_hotspot_key(code: KeyCode, view: &mut HotspotViewState, snapshot: Option<&CapturedSnapshot>) -> bool {
    // Grid navigation maps both zero and one row to selection index zero.
    // #[gamma::skip(literal.int_increment, reason = "Changing either empty fallback from zero to one cannot change any grid selection because both have last index zero after saturating_sub.")]
    let count = snapshot.map_or(0, |snapshot| snapshot.hotspots().map_or(0, |report| report.findings.len()));
    if grid::navigate(code, &mut view.selected, count) {
        return true;
    }
    match code {
        KeyCode::Char('[') => {
            view.sort = view.sort.previous();
            view.selected = 0;
        }
        KeyCode::Char(']') => {
            view.sort = view.sort.next();
            view.selected = 0;
        }
        KeyCode::Char('r') => {
            view.descending = !view.descending;
            view.selected = 0;
        }
        _ => return false,
    }
    true
}
