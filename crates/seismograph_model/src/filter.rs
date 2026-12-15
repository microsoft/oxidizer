// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Typed whole-record selection by captured stack provenance.

use std::fmt;
use std::sync::Arc;

use foldhash::{HashMap, HashMapExt};
use seismograph::recorder::event::{Address, EventKind, EventPayload};
use seismograph::recorder::io::IoOperationId;

use crate::capture::Storage;
use crate::runtime::{self, TaskKey};

/// Which captured stack identifies runtime activity.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum RuntimeStackMode {
    /// Classify each runtime event by its own captured stack.
    #[default]
    Event,
    /// Classify task activity by the first retained spawn stack.
    Spawn,
}

/// A definite selection decision, or one that needs unavailable frames.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Match {
    /// The stack satisfies the filter.
    Included,
    /// The stack does not satisfy the filter.
    Excluded,
    /// Missing or invalid symbols prevent a definite decision.
    Unknown,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum Rule {
    Crate(String),
    Module(String),
    Function(String),
}

impl Rule {
    fn matches(&self, path: &str) -> bool {
        match self {
            Self::Crate(name) => path.split("::").next() == Some(name.as_str()),
            Self::Module(name) => path.strip_prefix(name).is_some_and(|suffix| suffix.starts_with("::")),
            Self::Function(name) => path == name,
        }
    }
}

/// Parsed include and exclude rules.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Filter {
    includes: Vec<Rule>,
    excludes: Vec<Rule>,
    include_text: String,
    exclude_text: String,
    show_unknown: bool,
    runtime_stack: RuntimeStackMode,
}

impl Filter {
    /// Parses include and exclude rule text.
    ///
    /// Rules use `crate:`, `module:`, or `function:` prefixes. Commas and
    /// whitespace separate rules.
    ///
    /// # Errors
    ///
    /// Returns an error when a rule has an unknown prefix or an invalid Rust
    /// path.
    pub fn parse(includes: &str, excludes: &str, show_unknown: bool, runtime_stack: RuntimeStackMode) -> Result<Self, ParseError> {
        Ok(Self {
            includes: parse_rules(includes)?,
            excludes: parse_rules(excludes)?,
            include_text: includes.to_owned(),
            exclude_text: excludes.to_owned(),
            show_unknown,
            runtime_stack,
        })
    }

    /// Returns the original include rule text.
    #[must_use]
    pub fn includes(&self) -> &str {
        &self.include_text
    }

    /// Returns the original exclude rule text.
    #[must_use]
    pub fn excludes(&self) -> &str {
        &self.exclude_text
    }

    /// Returns whether unknown stacks are selected.
    #[must_use]
    pub const fn show_unknown(&self) -> bool {
        self.show_unknown
    }

    /// Returns the runtime stack policy.
    #[must_use]
    pub const fn runtime_stack(&self) -> &RuntimeStackMode {
        &self.runtime_stack
    }

    /// Returns whether this filter contains an include or exclude rule.
    #[must_use]
    pub fn is_active(&self) -> bool {
        !self.includes.is_empty() || !self.excludes.is_empty()
    }

    /// Classifies cached stack provenance.
    #[must_use]
    pub fn classify(&self, provenance: &StackProvenance) -> Match {
        // #[gamma::skip(cond.always_false, reason = "An inactive filter has no include or exclude rules, so the remaining logic also returns Included.")]
        if !self.is_active() {
            return Match::Included;
        }
        let matches = |rules: &[Rule]| rules.iter().any(|rule| provenance.paths.iter().any(|path| rule.matches(path)));
        if matches(&self.excludes) {
            return Match::Excluded;
        }
        let included = self.includes.is_empty() || matches(&self.includes);
        if provenance.incomplete && (!included || !self.excludes.is_empty()) {
            return Match::Unknown;
        }
        if included { Match::Included } else { Match::Excluded }
    }

    /// Returns whether a classification is selected.
    #[must_use]
    pub fn accepts(&self, classification: Match) -> bool {
        !self.is_active() || classification == Match::Included || (classification == Match::Unknown && self.show_unknown)
    }
}

/// Cached normalized symbol owners for one captured stack.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StackProvenance {
    paths: Box<[Arc<str>]>,
    incomplete: bool,
}

impl StackProvenance {
    /// Builds provenance from resolved symbol names.
    #[must_use]
    pub fn from_symbols<'a>(symbols: impl IntoIterator<Item = Option<&'a str>>) -> Self {
        let mut paths = Vec::new();
        let mut incomplete = false;
        for symbol in symbols {
            if let Some(path) = symbol.and_then(symbol_path) {
                paths.push(Arc::<str>::from(path));
            } else {
                incomplete = true;
            }
        }
        incomplete |= paths.is_empty();
        Self {
            paths: paths.into_boxed_slice(),
            incomplete,
        }
    }

    fn from_preparsed<'a>(symbols: impl IntoIterator<Item = Option<&'a Arc<str>>>) -> Self {
        let mut paths = Vec::new();
        let mut incomplete = false;
        for symbol in symbols {
            if let Some(path) = symbol {
                paths.push(Arc::clone(path));
            } else {
                incomplete = true;
            }
        }
        // #[gamma::skip(stmt.delete_assign, tag = "equivalent", reason = "This helper visits only interned nonempty stacks. If no path is found, at least one unresolved frame already marked the stack incomplete.")]
        incomplete |= paths.is_empty();
        Self {
            paths: paths.into_boxed_slice(),
            incomplete,
        }
    }

    pub(crate) fn merged<'a>(provenances: impl IntoIterator<Item = &'a Self>) -> Self {
        let mut paths = Vec::new();
        let mut incomplete = false;
        for provenance in provenances {
            paths.extend(provenance.paths.iter().cloned());
            incomplete |= provenance.incomplete;
        }
        // #[gamma::skip(iter.remove_sort, reason = "Classification checks membership only. The merged path order is not observable.")]
        paths.sort_unstable();
        // #[gamma::skip(iter.remove_dedup, reason = "Classification checks membership only. Duplicate merged paths do not change a result.")]
        paths.dedup();
        // #[gamma::skip(stmt.delete_assign, reason = "If every merged path list is empty, every source provenance is already marked incomplete.")]
        incomplete |= paths.is_empty();
        Self {
            paths: paths.into_boxed_slice(),
            incomplete,
        }
    }
}

/// Selected and unknown counts for one filter domain.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SelectionCounts {
    /// Records considered by the filter.
    pub reported: u64,
    /// Records included in the model.
    pub selected: u64,
    /// Records whose stack provenance was incomplete.
    pub unknown: u64,
}

impl SelectionCounts {
    pub(crate) fn observe(&mut self, filter: &Filter, classification: Match) -> bool {
        self.reported = self.reported.saturating_add(1);
        self.unknown = self.unknown.saturating_add(u64::from(classification == Match::Unknown));
        let selected = filter.accepts(classification);
        self.selected = self.selected.saturating_add(u64::from(selected));
        selected
    }

    pub(crate) fn unfiltered(total: usize) -> Self {
        // #[gamma::skip(expr.decrement, reason = "A usize selection count always fits in u64 on supported Rust targets.")]
        let total = u64::try_from(total).unwrap_or(u64::MAX);
        Self {
            reported: total,
            selected: total,
            unknown: 0,
        }
    }
}

/// Selection counts attached to one immutable model.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SelectionSummary {
    /// Whether include or exclude rules are active.
    pub active: bool,
    /// Retained event selection.
    pub events: SelectionCounts,
    /// Allocation-origin selection.
    pub allocations: SelectionCounts,
    /// Runtime-task selection.
    pub tasks: SelectionCounts,
}

pub(crate) fn full_summary(event_count: usize, allocation_count: usize, task_count: u64) -> SelectionSummary {
    SelectionSummary {
        active: false,
        events: SelectionCounts::unfiltered(event_count),
        allocations: SelectionCounts::unfiltered(allocation_count),
        tasks: SelectionCounts {
            reported: task_count,
            selected: task_count,
            unknown: 0,
        },
    }
}

const PROVENANCE_MASK: u32 = (1 << 30) - 1;
const IS_RUNTIME_BIT: u32 = 1 << 30;
const IS_ALLOCATION_BIT: u32 = 1 << 31;

pub(crate) struct Index {
    pub(crate) capture_allocations: Arc<crate::allocations::Model>,
    pub(crate) capture_task_history: Arc<crate::task_history::Model>,
    pub(crate) alloc_record_by_event: Box<[u32]>,
    pub(crate) history_by_event: Box<[u32]>,
    provenances: Box<[StackProvenance]>,
    event_provenance: Box<[u32]>,
    task_by_key: HashMap<TaskKey, (u32, u32)>,
    spawn_provenance_by_task: Box<[u32]>,
    actor_by_event: Box<[u32]>,
    pub(crate) runtime_source: Option<seismograph_runtime::snapshot::Snapshot>,
}

pub(crate) struct Selection {
    pub(crate) events: Vec<usize>,
    pub(crate) summary: SelectionSummary,
}

impl Index {
    pub(crate) fn new(
        storage: &Storage,
        capture_allocations: Arc<crate::allocations::Model>,
        capture_task_history: Arc<crate::task_history::Model>,
        runtime_source: Option<seismograph_runtime::snapshot::Snapshot>,
        runtime_model: &runtime::Model,
    ) -> Result<Self, crate::Error> {
        let mut parsed_symbols = HashMap::<Address, Option<Arc<str>>>::with_capacity(storage.symbols.len());
        for symbol in &storage.symbols {
            let parsed = symbol.name.as_deref().and_then(symbol_path).map(Arc::<str>::from);
            parsed_symbols.insert(symbol.address, parsed);
        }
        // #[gamma::skip(literal.int_decrement, literal.int_increment, reason = "This value changes only the initial allocation capacity.")]
        let mut provenances = Vec::with_capacity(storage.stacks.len().saturating_add(1));
        provenances.push(StackProvenance::from_symbols(std::iter::empty()));
        provenances.extend(storage.stacks.iter().map(|stack| {
            StackProvenance::from_preparsed(stack.iter().map(|address| parsed_symbols.get(address).and_then(Option::as_ref)))
        }));
        let direct = |stack: Option<&crate::StackId>| -> Result<u32, crate::Error> {
            let index = stack
                .and_then(|id| usize::try_from(id.get()).ok())
                .and_then(|index| index.checked_add(1))
                .unwrap_or(0);
            provenance_index(index)
        };
        let mut event_provenance = Vec::with_capacity(storage.events.len());
        let mut io_events = HashMap::<IoOperationId, Vec<usize>>::new();
        for (index, event) in storage.events.iter().enumerate() {
            // #[gamma::skip(try.propagate_to_unwrap, reason = "A retained stack index cannot exceed 2^30 because the validated stack table uses compact stack identities.")]
            let mut packed = direct(event.call_site.stack_id().as_ref())?;
            if event.kind == EventKind::Allocation {
                packed |= IS_ALLOCATION_BIT;
            }
            // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "IS_RUNTIME_BIT only guards skipping the EventPayload::Runtime check during select; checking all events against EventPayload::Runtime produces the exact same result.")]
            if matches!(event.payload, EventPayload::Runtime(_)) {
                packed |= IS_RUNTIME_BIT;
            }
            event_provenance.push(packed);
            if let EventPayload::Io(payload) = event.payload {
                io_events.entry(payload.operation_id).or_default().push(index);
            }
        }
        for indices in io_events.into_values() {
            let provenance = StackProvenance::merged(
                indices
                    .iter()
                    .map(|&index| &provenances[usize::try_from(event_provenance[index] & PROVENANCE_MASK).expect("u32 fits in usize")]),
            );
            // #[gamma::skip(try.propagate_to_unwrap, literal.str_to_empty, literal.str_to_xyzzy, reason = "This error needs more than 2^30 merged provenances, which cannot fit in memory on supported targets.")]
            let provenance_idx = provenance_index(provenances.len())?;
            provenances.push(provenance);
            for index in indices {
                let flags = event_provenance[index] & !PROVENANCE_MASK;
                event_provenance[index] = provenance_idx | flags;
            }
        }

        let total_tasks = usize::try_from(runtime_model.summary().tasks).unwrap_or(
            // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "total_tasks is only a HashMap/Vec capacity hint and never changes contents.")]
            0,
        );
        let mut task_by_key = HashMap::with_capacity(total_tasks);
        let mut spawn_provenance_by_task = Vec::with_capacity(total_tasks);
        let mut actor_by_event = vec![u32::MAX; storage.events.len()];
        for runtime in runtime_model.runtimes() {
            for task in runtime.tasks() {
                let key = task.key().clone();
                // #[gamma::skip(try.propagate_to_unwrap, reason = "More than u32::MAX runtime tasks cannot fit in a valid in-memory snapshot on supported targets.")]
                let task_index = task_index(spawn_provenance_by_task.len())?;
                // #[gamma::skip(try.propagate_to_unwrap, reason = "A retained spawn stack index cannot exceed 2^30 because the validated stack table uses compact stack identities.")]
                let provenance = direct(task.call_site().stack_id().as_ref())?;
                spawn_provenance_by_task.push(provenance);
                task_by_key.insert(key, (task_index, provenance));
                for index in task.events().index_iter() {
                    *actor_by_event
                        .get_mut(index)
                        .expect("runtime task events belong to the same validated capture") = task_index;
                }
            }
        }

        let mut alloc_record_by_event = vec![u32::MAX; storage.events.len()];
        for (record_idx, record) in capture_allocations.records().enumerate() {
            let event_idx = usize::try_from(record.event_id().get()).expect("validated event index fits in usize");
            alloc_record_by_event[event_idx] = u32::try_from(record_idx).expect("record count fits in 32 bits");
        }
        let mut history_by_event = vec![u32::MAX; storage.events.len()];
        for (history_idx, history) in capture_task_history.histories().iter().enumerate() {
            let history_idx = u32::try_from(history_idx).expect("history count fits in 32 bits");
            for event in history.events() {
                let event_idx = usize::try_from(event.event_id().get()).expect("validated event index fits in usize");
                history_by_event[event_idx] = history_idx;
            }
        }

        Ok(Self {
            capture_allocations,
            capture_task_history,
            alloc_record_by_event: alloc_record_by_event.into_boxed_slice(),
            history_by_event: history_by_event.into_boxed_slice(),
            provenances: provenances.into_boxed_slice(),
            event_provenance: event_provenance.into_boxed_slice(),
            task_by_key,
            spawn_provenance_by_task: spawn_provenance_by_task.into_boxed_slice(),
            actor_by_event: actor_by_event.into_boxed_slice(),
            runtime_source,
        })
    }

    pub(crate) fn select(&self, storage: &Storage, filter: &Filter) -> Selection {
        let classifications = self
            .provenances
            .iter()
            .map(|provenance| filter.classify(provenance))
            .collect::<Vec<_>>();
        let mut summary = SelectionSummary {
            active: filter.is_active(),
            ..SelectionSummary::default()
        };
        let mut visible_tasks = VisibleTasks::new(self.spawn_provenance_by_task.len());
        for (task_idx, &provenance) in self.spawn_provenance_by_task.iter().enumerate() {
            if summary
                .tasks
                .observe(filter, classifications[usize::try_from(provenance).expect("u32 fits in usize")])
            {
                visible_tasks.mark_index(task_idx);
            }
        }
        let spawn_mode = *filter.runtime_stack() == RuntimeStackMode::Spawn;
        let mut events = Vec::new();
        for (index, &packed) in self.event_provenance.iter().enumerate() {
            let is_alloc = (packed & IS_ALLOCATION_BIT) != 0;
            // #[gamma::skip(bitwise.and_to_xor, bitwise.and_to_or, literal.int_increment, tag = "equivalent", reason = "is_runtime only avoids reading storage.events[index] for non-runtime events; runtime payload matching still validates EventPayload::Runtime.")]
            let is_runtime = (packed & IS_RUNTIME_BIT) != 0;
            let direct_provenance = packed & PROVENANCE_MASK;
            if !spawn_mode {
                let classification = classifications[usize::try_from(direct_provenance).expect("u32 fits in usize")];
                let selected = summary.events.observe(filter, classification);
                if is_alloc {
                    summary.allocations.observe(filter, classification);
                }
                if !selected {
                    continue;
                }
                if is_runtime
                    && let EventPayload::Runtime(payload) = storage.events[index].payload
                    && let Some(key) = runtime::task_key(storage.events[index].kind, payload)
                {
                    let &(task_idx, _) = self
                        .task_by_key
                        .get(&key)
                        .expect("every runtime task event belongs to a retained task in the capture");
                    visible_tasks.mark_actor(task_idx);
                    events.push(index);
                    continue;
                }
                visible_tasks.mark_actor(self.actor_by_event[index]);
                events.push(index);
                continue;
            }
            let task_entry = if is_runtime
                && let EventPayload::Runtime(payload) = storage.events[index].payload
                && let Some(key) = runtime::task_key(storage.events[index].kind, payload)
            {
                self.task_by_key.get(&key).copied()
            } else {
                None
            };
            let provenance = task_entry.map_or(direct_provenance, |(_, provenance)| provenance);
            let classification = classifications[usize::try_from(provenance).expect("u32 fits in usize")];
            let selected = summary.events.observe(filter, classification);
            if is_alloc {
                summary.allocations.observe(filter, classification);
            }
            if !selected {
                continue;
            }
            if task_entry.is_none() {
                visible_tasks.mark_actor(self.actor_by_event[index]);
            }
            events.push(index);
        }
        // #[gamma::skip(expr.decrement, reason = "A usize task count always fits in u64 on supported Rust targets.")]
        summary.tasks.selected = u64::try_from(visible_tasks.count).unwrap_or(u64::MAX);
        Selection { events, summary }
    }

    pub(crate) fn runtime_source(&self) -> Option<&seismograph_runtime::snapshot::Snapshot> {
        self.runtime_source.as_ref()
    }
}

struct VisibleTasks {
    flags: Vec<bool>,
    count: usize,
}

impl VisibleTasks {
    fn new(task_count: usize) -> Self {
        Self {
            flags: vec![false; task_count],
            count: 0,
        }
    }

    fn mark_index(&mut self, index: usize) {
        let slot = &mut self.flags[index];
        if !*slot {
            *slot = true;
            self.count += 1;
        }
    }

    fn mark_actor(&mut self, actor: u32) {
        if actor != u32::MAX {
            self.mark_index(usize::try_from(actor).expect("u32 fits in usize"));
        }
    }
}

fn provenance_index(index: usize) -> Result<u32, crate::Error> {
    let index = compact_index(index, "stack provenance index exceeds 32 bits")?;
    if index > PROVENANCE_MASK {
        Err(crate::Error::message("stack provenance index exceeds 30-bit storage limit"))
    } else {
        Ok(index)
    }
}

fn compact_index(index: usize, message: &'static str) -> Result<u32, crate::Error> {
    u32::try_from(index).map_err(|source| crate::Error::source(message, source))
}

fn task_index(index: usize) -> Result<u32, crate::Error> {
    let index = compact_index(index, "runtime task index exceeds 32 bits")?;
    if index == u32::MAX {
        Err(crate::Error::message("runtime task count cannot use the reserved maximum value"))
    } else {
        Ok(index)
    }
}

/// Invalid filter rule text.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ParseError {
    rule: String,
    reason: &'static str,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid filter rule {:?}: {}", self.rule, self.reason)
    }
}

impl std::error::Error for ParseError {}

fn parse_rules(text: &str) -> Result<Vec<Rule>, ParseError> {
    text.split(|character: char| character == ',' || character.is_whitespace())
        .filter(|token| !token.is_empty())
        .map(|token| {
            let invalid = |reason| ParseError {
                rule: token.to_owned(),
                reason,
            };
            let (kind, target) = token.split_once(':').ok_or_else(|| invalid("use crate:, module:, or function:"))?;
            let segments = target.split("::").collect::<Vec<_>>();
            if !segments.iter().all(|segment| identifier(segment)) {
                return Err(invalid("target must contain nonempty Rust identifiers separated by ::"));
            }
            match (kind, segments.len()) {
                ("crate", 1) => Ok(Rule::Crate(target.to_owned())),
                ("crate", _) => Err(invalid("crate target must be a single crate name")),
                ("module", 2..) => Ok(Rule::Module(target.to_owned())),
                ("function", 2..) => Ok(Rule::Function(target.to_owned())),
                ("module" | "function", _) => Err(invalid("target must include its crate, for example my_crate::name")),
                (_, _) => Err(invalid("use crate:, module:, or function:")),
            }
        })
        .collect()
}

fn identifier(segment: &str) -> bool {
    let segment = segment.strip_prefix("r#").unwrap_or(segment);
    let mut characters = segment.chars();
    characters
        .next()
        .is_some_and(|character| character == '_' || character.is_alphabetic())
        && characters.all(|character| character == '_' || character.is_alphanumeric())
}

fn symbol_path(symbol: &str) -> Option<String> {
    let symbol = symbol.trim();
    // #[gamma::skip(cond.always_false, reason = "The final identifier validation also rejects an empty symbol, so this early return does not change the result.")]
    if symbol.is_empty() {
        return None;
    }
    let mut path = if symbol.starts_with('<') {
        // #[gamma::skip(literal.int_increment, reason = "angle_end starts with depth one. Skipping the known opening byte and adding the same offset produces the same closing index.")]
        let end = angle_end(symbol, 0)?;
        let qualified = &symbol[1..end];
        let owner = symbol_path(&qualified[..qualified_owner_end(qualified)])?;
        let suffix = &symbol[end + 1..];
        if !suffix.starts_with("::") {
            return None;
        }
        format!("{owner}{}", strip_generics(suffix)?)
    } else {
        strip_generics(symbol)?
    };
    if let Some((owner, hash)) = path.rsplit_once("::")
        && hash.len() == 17
        && hash.starts_with('h')
        && hash[1..].bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        path.truncate(owner.len());
    }
    path.split("::")
        .all(|part| identifier(part) || part == "{{closure}}" || part == "{{async_block}}")
        .then_some(path)
}

fn qualified_owner_end(qualified: &str) -> usize {
    let mut depth = 0_usize;
    for (position, character) in qualified.char_indices() {
        match character {
            '<' => depth = depth.saturating_add(1),
            // #[gamma::skip(literal.int_increment, reason = "In valid demangled qualified syntax, an inner close is followed by a path segment, not a depth-zero ` as ` separator.")]
            '>' => depth = depth.saturating_sub(1),
            // #[gamma::skip(logical.and_remove_right, literal.str_to_empty, reason = "In valid demangled qualified syntax, every depth-zero space starts the ` as ` separator. Other spaces make the final path invalid.")]
            ' ' if depth == 0 && qualified[position..].starts_with(" as ") => return position,
            _ => {}
        }
    }
    qualified.len()
}

fn angle_end(text: &str, start: usize) -> Option<usize> {
    let mut depth = 1_usize;
    for (offset, [previous, byte]) in text.as_bytes()[start..].array_windows::<2>().enumerate() {
        match byte {
            b'<' => depth += 1,
            b'>' if *previous != b'-' => {
                if depth == 1 {
                    return Some(start + offset + 1);
                }
                depth -= 1;
            }
            _ => {}
        }
    }
    None
}

fn strip_generics(text: &str) -> Option<String> {
    let mut path = String::new();
    let mut rest = text;
    while let Some(start) = rest.find('<') {
        path.push_str(&rest[..start]);
        if path.ends_with("::") {
            path.truncate(path.len() - 2);
        }
        let end = angle_end(rest, start)?;
        // #[gamma::skip(stmt.delete_assign, reason = "Deleting this update repeats the same generic segment forever.")]
        rest = &rest[end + 1..];
    }
    path.push_str(rest);
    Some(path)
}

#[cfg(test)]
mod tests {
    use super::{PROVENANCE_MASK, compact_index, provenance_index, qualified_owner_end, task_index};

    #[test]
    fn compact_filter_indexes_reject_overflow_and_reserved_values() {
        assert!(
            compact_index(usize::MAX, "overflow")
                .unwrap_err()
                .to_string()
                .starts_with("overflow")
        );
        assert_eq!(provenance_index(PROVENANCE_MASK as usize).unwrap(), PROVENANCE_MASK);
        assert_eq!(
            provenance_index(PROVENANCE_MASK as usize + 1).unwrap_err().to_string(),
            "stack provenance index exceeds 30-bit storage limit"
        );
        if usize::BITS > u32::BITS {
            assert!(
                provenance_index(u32::MAX as usize + 1)
                    .unwrap_err()
                    .to_string()
                    .starts_with("stack provenance index exceeds 32 bits")
            );
        }
        assert_eq!(
            task_index(u32::MAX as usize).unwrap_err().to_string(),
            "runtime task count cannot use the reserved maximum value"
        );
        if usize::BITS > u32::BITS {
            assert!(
                task_index(u32::MAX as usize + 1)
                    .unwrap_err()
                    .to_string()
                    .starts_with("runtime task index exceeds 32 bits")
            );
        }
    }

    #[test]
    fn qualified_owner_boundaries_ignore_nested_trait_qualifiers() {
        let qualified = "app::Outer<<app::Inner as app::Trait>::Item> as pool::Run";
        assert_eq!(qualified_owner_end(qualified), qualified.rfind(" as pool::Run").unwrap());
        assert_eq!(qualified_owner_end("app::Worker as pool::Run"), "app::Worker".len());
        assert_eq!(qualified_owner_end("app::Worker"), "app::Worker".len());
    }
}
