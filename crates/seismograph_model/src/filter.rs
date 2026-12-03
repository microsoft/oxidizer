// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Typed whole-record selection by captured stack provenance.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::Arc;

use seismograph::recorder::event::{EventKind, EventPayload};
use seismograph::recorder::io::IoOperationId;

use crate::capture::Storage;
use crate::runtime::{self, TaskKey};

/// Which captured stack identifies runtime activity.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum RuntimeStackMode {
    /// Classify each runtime event by its own captured stack.
    #[default]
    Event,
    /// Classify task activity by the first retained spawn or enqueue stack.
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
    paths: Box<[String]>,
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
                paths.push(path);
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

pub(crate) struct Index {
    pub(crate) capture_allocations: Arc<crate::allocations::Model>,
    pub(crate) capture_task_history: Arc<crate::task_history::Model>,
    provenances: Box<[StackProvenance]>,
    event_provenance: Box<[u32]>,
    spawn_provenance: HashMap<TaskKey, u32>,
    task_keys: Box<[TaskKey]>,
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
        let symbols = storage
            .symbols
            .iter()
            .map(|symbol| (symbol.address, symbol.name.as_deref()))
            .collect::<HashMap<_, _>>();
        // #[gamma::skip(literal.int_decrement, literal.int_increment, reason = "This value changes only the initial allocation capacity.")]
        let mut provenances = Vec::with_capacity(storage.stacks.len().saturating_add(1));
        provenances.push(StackProvenance::from_symbols(std::iter::empty()));
        provenances.extend(
            storage
                .stacks
                .iter()
                .map(|stack| StackProvenance::from_symbols(stack.iter().map(|address| symbols.get(address).copied().flatten()))),
        );
        let direct = |stack: Option<&crate::StackId>| -> Result<u32, crate::Error> {
            let index = stack
                .and_then(|id| usize::try_from(id.get()).ok())
                .and_then(|index| index.checked_add(1))
                .unwrap_or(0);
            // #[gamma::skip(literal.str_to_empty, literal.str_to_xyzzy, reason = "This error needs more than u32::MAX retained stacks, which cannot fit in a valid snapshot on supported targets.")]
            compact_index(index, "stack provenance index exceeds 32 bits")
        };
        let mut event_provenance = Vec::with_capacity(storage.events.len());
        for event in &storage.events {
            // #[gamma::skip(try.propagate_to_unwrap, reason = "A retained stack index cannot exceed u32::MAX because the validated stack table uses compact stack identities.")]
            event_provenance.push(direct(event.stack.as_ref())?);
        }

        let mut io_events = HashMap::<IoOperationId, Vec<usize>>::new();
        for (index, event) in storage.events.iter().enumerate() {
            if let EventPayload::Io(payload) = event.payload {
                io_events.entry(payload.operation_id).or_default().push(index);
            }
        }
        for indices in io_events.into_values() {
            let provenance = StackProvenance::merged(
                indices
                    .iter()
                    .map(|&index| &provenances[usize::try_from(event_provenance[index]).expect("u32 fits in usize")]),
            );
            // #[gamma::skip(try.propagate_to_unwrap, literal.str_to_empty, literal.str_to_xyzzy, reason = "This error needs more than u32::MAX merged provenances, which cannot fit in memory on supported targets.")]
            let provenance_index = compact_index(provenances.len(), "stack provenance index exceeds 32 bits")?;
            provenances.push(provenance);
            for index in indices {
                event_provenance[index] = provenance_index;
            }
        }

        let mut spawn_provenance = HashMap::new();
        let mut task_keys = Vec::new();
        let mut actor_by_event = vec![u32::MAX; storage.events.len()];
        for runtime in runtime_model.runtimes() {
            for task in runtime.tasks() {
                let key = task.key().clone();
                // #[gamma::skip(try.propagate_to_unwrap, reason = "More than u32::MAX runtime tasks cannot fit in a valid in-memory snapshot on supported targets.")]
                let task_index = task_index(task_keys.len())?;
                task_keys.push(key.clone());
                // #[gamma::skip(try.propagate_to_unwrap, reason = "A retained spawn stack index cannot exceed u32::MAX because the validated stack table uses compact stack identities.")]
                spawn_provenance.insert(key, direct(task.spawn_stack().as_ref())?);
                for event in task.events().iter() {
                    let index = usize::try_from(event.id().get()).expect("validated event identities fit the platform index");
                    *actor_by_event
                        .get_mut(index)
                        .expect("runtime task events belong to the same validated capture") = task_index;
                }
            }
        }

        Ok(Self {
            capture_allocations,
            capture_task_history,
            provenances: provenances.into_boxed_slice(),
            event_provenance: event_provenance.into_boxed_slice(),
            spawn_provenance,
            task_keys: task_keys.into_boxed_slice(),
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
        let mut visible_tasks = self
            .spawn_provenance
            .iter()
            .filter_map(|(key, &provenance)| {
                summary
                    .tasks
                    .observe(filter, classifications[usize::try_from(provenance).expect("u32 fits in usize")])
                    .then_some(key.clone())
            })
            .collect::<HashSet<_>>();
        let mut events = Vec::new();
        for (index, event) in storage.events.iter().enumerate() {
            let task = runtime::task_key(event.kind, event.payload);
            let provenance = if *filter.runtime_stack() == RuntimeStackMode::Spawn {
                task.as_ref()
                    .and_then(|key| self.spawn_provenance.get(key))
                    .copied()
                    .unwrap_or(self.event_provenance[index])
            } else {
                self.event_provenance[index]
            };
            let provenance = usize::try_from(provenance).expect("u32 fits in usize");
            let selected = summary.events.observe(filter, classifications[provenance]);
            if event.kind == EventKind::Allocation {
                summary.allocations.observe(filter, classifications[provenance]);
            }
            if !selected {
                continue;
            }
            let actor = usize::try_from(self.actor_by_event[index])
                .ok()
                .and_then(|task_index| self.task_keys.get(task_index))
                .cloned();
            if let Some(task) = task.or(actor) {
                visible_tasks.insert(task);
            }
            events.push(index);
        }
        // #[gamma::skip(expr.decrement, reason = "A usize task count always fits in u64 on supported Rust targets.")]
        summary.tasks.selected = u64::try_from(visible_tasks.len()).unwrap_or(u64::MAX);
        Selection { events, summary }
    }

    pub(crate) fn full_summary(&self, storage: &Storage) -> SelectionSummary {
        SelectionSummary {
            active: false,
            events: SelectionCounts::unfiltered(storage.events.len()),
            allocations: SelectionCounts::unfiltered(storage.events.iter().filter(|event| event.kind == EventKind::Allocation).count()),
            tasks: SelectionCounts::unfiltered(self.spawn_provenance.len()),
        }
    }

    pub(crate) fn selected_runtime_source(&self, storage: &Storage, events: &[usize]) -> Option<seismograph_runtime::snapshot::Snapshot> {
        let mut source = self.runtime_source.clone()?;
        let visible_workers = events
            .iter()
            .filter_map(|&index| {
                let EventPayload::Runtime(payload) = storage.events[index].payload else {
                    return None;
                };
                Some((payload.runtime_id, payload.worker_id?))
            })
            .collect::<HashSet<_>>();
        for runtime in &mut source.runtimes {
            runtime.workers.retain(|worker| visible_workers.contains(&(runtime.id, worker.id)));
        }
        Some(source)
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
    use super::{compact_index, qualified_owner_end, task_index};

    #[test]
    fn compact_filter_indexes_reject_overflow_and_reserved_values() {
        assert!(
            compact_index(usize::MAX, "overflow")
                .unwrap_err()
                .to_string()
                .starts_with("overflow")
        );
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
