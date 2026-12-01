// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Cache operations, outcomes, exact ratios, and tier summaries.
//!
//! A tier identity combines the producer object identity with its primary or
//! fallback role. Every retained cache event becomes one direct child operation
//! of its tier.

use std::collections::{BTreeMap, HashMap};

use seismograph::recorder::event::{EventKind, EventPayload, ObjectId};
use seismograph::recorder::thread::ThreadId;

use crate::build::{EventObservation, EventObserver};
use crate::capture::Storage;
use crate::{Error, EventId, StackId};

/// Primary or fallback role of one cache tier.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum TierRole {
    /// The primary cache path.
    Primary,
    /// A fallback cache path.
    Fallback,
}

/// Composite identity of one cache tier.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct TierKey {
    id: ObjectId,
    role: TierRole,
}

/// Typed cache outcome.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[non_exhaustive]
pub enum Outcome {
    /// A normal lookup returned an entry.
    Hit,
    /// A normal lookup missed.
    Miss,
    /// A normal lookup found an expired entry.
    Expired,
    /// A normal lookup failed.
    GetError,
    /// An insert succeeded.
    Inserted,
    /// An insert was rejected.
    InsertRejected,
    /// An insert failed.
    InsertError,
    /// An invalidation succeeded.
    Invalidated,
    /// An invalidation failed.
    InvalidateError,
    /// A clear succeeded.
    Cleared,
    /// A clear failed.
    ClearError,
    /// A refresh lookup returned an entry.
    RefreshHit,
    /// A refresh lookup missed.
    RefreshMiss,
    /// A refresh lookup failed.
    RefreshError,
    /// An entry was evicted.
    Evicted,
    /// A cache-aside computation returned a value.
    ComputeSucceeded,
    /// A cache-aside computation failed.
    ComputeFailed,
    /// A cache-aside computation returned no value.
    ComputeReturnedNone,
    /// A fallback promotion succeeded.
    PromotionAccepted,
    /// A fallback promotion was rejected.
    PromotionRejected,
    /// A fallback promotion failed.
    PromotionFailed,
    /// A refresh was already active.
    RefreshSuppressed,
}

/// An exact fraction with no floating-point conversion.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExactRatio {
    numerator: u64,
    denominator: u64,
}

/// Summary of all retained cache data.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Summary {
    tiers: u64,
    events: u64,
    hits: u64,
    misses: u64,
    errors: u64,
    lookups: u64,
    non_lookup_events: u64,
}

/// Summary of one cache tier.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TierSummary {
    events: u64,
    hits: u64,
    misses: u64,
    errors: u64,
    lookups: u64,
    non_lookup_events: u64,
}

/// Count of one typed outcome.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OutcomeSummary {
    outcome: Outcome,
    events: u64,
}

/// Eager cache domain for one capture.
#[derive(Debug)]
pub struct Model {
    summary: Summary,
    tiers: Box<[Tier]>,
    tiers_by_key: HashMap<TierKey, usize>,
}

/// One cache tier with direct operation and outcome collections.
#[derive(Debug)]
pub struct Tier {
    key: TierKey,
    summary: TierSummary,
    operations: Box<[Operation]>,
    outcomes: Box<[OutcomeSummary]>,
}

/// One retained cache operation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Operation {
    event_id: EventId,
    thread_id: ThreadId,
    outcome: Outcome,
    stack_id: Option<StackId>,
}

pub(crate) struct Builder {
    event_indices: Vec<usize>,
}

impl TierKey {
    /// Creates a composite tier identity.
    #[must_use]
    pub const fn new(id: ObjectId, role: TierRole) -> Self {
        Self { id, role }
    }

    /// Returns the producer tier identity.
    #[must_use]
    pub const fn id(&self) -> ObjectId {
        self.id
    }

    /// Returns the primary or fallback role.
    #[must_use]
    pub const fn role(&self) -> &TierRole {
        &self.role
    }
}

impl ExactRatio {
    /// Creates an exact ratio when the denominator is nonzero.
    #[must_use]
    pub const fn new(numerator: u64, denominator: u64) -> Option<Self> {
        if denominator == 0 {
            None
        } else {
            Some(Self { numerator, denominator })
        }
    }

    /// Returns the numerator.
    #[must_use]
    pub const fn numerator(&self) -> u64 {
        self.numerator
    }

    /// Returns the denominator.
    #[must_use]
    pub const fn denominator(&self) -> u64 {
        self.denominator
    }

    /// Returns whether this ratio is at least an integer percentage.
    #[must_use]
    pub fn is_at_least_percent(&self, percent: u64) -> bool {
        u128::from(self.numerator).saturating_mul(100) >= u128::from(self.denominator).saturating_mul(u128::from(percent))
    }

    /// Returns the truncated integer percentage.
    #[must_use]
    pub fn percent(&self) -> u64 {
        u64::try_from(u128::from(self.numerator).saturating_mul(100) / u128::from(self.denominator)).unwrap_or(u64::MAX)
    }
}

impl Summary {
    /// Returns distinct composite tiers.
    #[must_use]
    pub const fn tiers(&self) -> u64 {
        self.tiers
    }

    /// Returns all retained cache events.
    #[must_use]
    pub const fn events(&self) -> u64 {
        self.events
    }

    /// Returns hit outcomes.
    #[must_use]
    pub const fn hits(&self) -> u64 {
        self.hits
    }

    /// Returns miss outcomes.
    #[must_use]
    pub const fn misses(&self) -> u64 {
        self.misses
    }

    /// Returns error outcomes.
    #[must_use]
    pub const fn errors(&self) -> u64 {
        self.errors
    }

    /// Returns hits, misses, and errors.
    #[must_use]
    pub const fn lookups(&self) -> u64 {
        self.lookups
    }

    /// Returns events that are not hit, miss, or error outcomes.
    #[must_use]
    pub const fn non_lookup_events(&self) -> u64 {
        self.non_lookup_events
    }
}

impl TierSummary {
    /// Returns all retained events for this tier.
    #[must_use]
    pub const fn events(&self) -> u64 {
        self.events
    }

    /// Returns hit outcomes.
    #[must_use]
    pub const fn hits(&self) -> u64 {
        self.hits
    }

    /// Returns miss outcomes.
    #[must_use]
    pub const fn misses(&self) -> u64 {
        self.misses
    }

    /// Returns error outcomes.
    #[must_use]
    pub const fn errors(&self) -> u64 {
        self.errors
    }

    /// Returns hits, misses, and errors.
    #[must_use]
    pub const fn lookups(&self) -> u64 {
        self.lookups
    }

    /// Returns events that are not hit, miss, or error outcomes.
    #[must_use]
    pub const fn non_lookup_events(&self) -> u64 {
        self.non_lookup_events
    }

    /// Returns the exact hit ratio when this tier has lookup outcomes.
    #[must_use]
    pub const fn hit_ratio(&self) -> Option<ExactRatio> {
        ExactRatio::new(self.hits, self.lookups)
    }

    /// Returns the exact miss ratio when this tier has lookup outcomes.
    #[must_use]
    pub const fn miss_ratio(&self) -> Option<ExactRatio> {
        ExactRatio::new(self.misses, self.lookups)
    }

    /// Returns the exact error ratio when this tier has lookup outcomes.
    #[must_use]
    pub const fn error_ratio(&self) -> Option<ExactRatio> {
        ExactRatio::new(self.errors, self.lookups)
    }
}

impl OutcomeSummary {
    /// Returns the typed outcome.
    #[must_use]
    pub const fn outcome(&self) -> &Outcome {
        &self.outcome
    }

    /// Returns retained events with this outcome.
    #[must_use]
    pub const fn events(&self) -> u64 {
        self.events
    }
}

impl Model {
    /// Returns the capture-wide cache summary.
    #[must_use]
    pub const fn summary(&self) -> &Summary {
        &self.summary
    }

    /// Returns tiers in composite identity order.
    #[must_use]
    pub fn tiers(&self) -> &[Tier] {
        &self.tiers
    }

    /// Returns a tier by its composite identity.
    #[must_use]
    pub fn get(&self, key: &TierKey) -> Option<&Tier> {
        self.tiers_by_key.get(key).and_then(|&index| self.tiers.get(index))
    }
}

impl Tier {
    /// Returns the composite tier identity.
    #[must_use]
    pub const fn key(&self) -> &TierKey {
        &self.key
    }

    /// Returns this tier's summary.
    #[must_use]
    pub const fn summary(&self) -> &TierSummary {
        &self.summary
    }

    /// Returns retained operations in source order.
    #[must_use]
    pub fn operations(&self) -> &[Operation] {
        &self.operations
    }

    /// Returns outcome counts in typed outcome order.
    #[must_use]
    pub fn outcomes(&self) -> &[OutcomeSummary] {
        &self.outcomes
    }
}

impl Operation {
    /// Returns the retained source event identity.
    #[must_use]
    pub fn event_id(&self) -> EventId {
        self.event_id.clone()
    }

    /// Returns the recorder thread identity.
    #[must_use]
    pub const fn thread_id(&self) -> ThreadId {
        self.thread_id
    }

    /// Returns the typed cache outcome.
    #[must_use]
    pub const fn outcome(&self) -> &Outcome {
        &self.outcome
    }

    /// Returns the retained stack identity.
    #[must_use]
    pub fn stack_id(&self) -> Option<StackId> {
        self.stack_id.clone()
    }
}

impl Builder {
    pub(crate) const fn new() -> Self {
        Self { event_indices: Vec::new() }
    }

    pub(crate) fn finish(self, storage: &Storage) -> Result<Model, Error> {
        let mut grouped = BTreeMap::<TierKey, Vec<Operation>>::new();
        for index in self.event_indices {
            let event = &storage.events[index];
            let outcome =
                Outcome::from_event_kind(event.kind).ok_or_else(|| Error::message("retained cache event has an unsupported outcome"))?;
            let key = tier_key(event.payload)
                .ok_or_else(|| Error::message("retained cache event does not contain an object or numeric payload"))?;
            grouped.entry(key).or_default().push(Operation {
                event_id: EventId::from_index(index).expect("cache source positions were validated while capture storage was built"),
                thread_id: event.thread_id,
                outcome,
                stack_id: event.stack.clone(),
            });
        }

        let mut tiers = Vec::with_capacity(grouped.len());
        let mut tiers_by_key = HashMap::with_capacity(grouped.len());
        for (key, operations) in grouped {
            let summary = tier_summary(&operations);
            let mut outcome_counts = BTreeMap::<Outcome, u64>::new();
            for operation in &operations {
                let count = outcome_counts.entry(operation.outcome.clone()).or_default();
                *count = count.saturating_add(1);
            }
            let outcomes = outcome_counts
                .into_iter()
                .map(|(outcome, events)| OutcomeSummary { outcome, events })
                .collect::<Vec<_>>()
                .into_boxed_slice();
            tiers_by_key.insert(key.clone(), tiers.len());
            tiers.push(Tier {
                key,
                summary,
                operations: operations.into_boxed_slice(),
                outcomes,
            });
        }
        let summary = tiers.iter().fold(
            Summary {
                tiers: u64::try_from(tiers.len()).unwrap_or(u64::MAX),
                ..Summary::default()
            },
            |mut total, tier| {
                total.events = total.events.saturating_add(tier.summary.events);
                total.hits = total.hits.saturating_add(tier.summary.hits);
                total.misses = total.misses.saturating_add(tier.summary.misses);
                total.errors = total.errors.saturating_add(tier.summary.errors);
                total.lookups = total.lookups.saturating_add(tier.summary.lookups);
                total.non_lookup_events = total.non_lookup_events.saturating_add(tier.summary.non_lookup_events);
                total
            },
        );
        Ok(Model {
            summary,
            tiers: tiers.into_boxed_slice(),
            tiers_by_key,
        })
    }
}

impl EventObserver for Builder {
    fn observe(&mut self, event: EventObservation) {
        if Outcome::from_event_kind(event.kind).is_some() {
            self.event_indices.push(event.index);
        }
    }
}

impl Outcome {
    /// Returns the producer event kind represented by this outcome.
    #[must_use]
    pub const fn event_kind(&self) -> EventKind {
        match self {
            Self::Hit => EventKind::CacheHit,
            Self::Miss => EventKind::CacheMiss,
            Self::Expired => EventKind::CacheExpired,
            Self::GetError => EventKind::CacheGetError,
            Self::Inserted => EventKind::CacheInserted,
            Self::InsertRejected => EventKind::CacheInsertRejected,
            Self::InsertError => EventKind::CacheInsertError,
            Self::Invalidated => EventKind::CacheInvalidated,
            Self::InvalidateError => EventKind::CacheInvalidateError,
            Self::Cleared => EventKind::CacheCleared,
            Self::ClearError => EventKind::CacheClearError,
            Self::RefreshHit => EventKind::CacheRefreshHit,
            Self::RefreshMiss => EventKind::CacheRefreshMiss,
            Self::RefreshError => EventKind::CacheRefreshError,
            Self::Evicted => EventKind::CacheEvicted,
            Self::ComputeSucceeded => EventKind::CacheComputeSucceeded,
            Self::ComputeFailed => EventKind::CacheComputeFailed,
            Self::ComputeReturnedNone => EventKind::CacheComputeReturnedNone,
            Self::PromotionAccepted => EventKind::CachePromotionAccepted,
            Self::PromotionRejected => EventKind::CachePromotionRejected,
            Self::PromotionFailed => EventKind::CachePromotionFailed,
            Self::RefreshSuppressed => EventKind::CacheRefreshSuppressed,
        }
    }

    fn from_event_kind(kind: EventKind) -> Option<Self> {
        Some(match kind {
            EventKind::CacheHit => Self::Hit,
            EventKind::CacheMiss => Self::Miss,
            EventKind::CacheExpired => Self::Expired,
            EventKind::CacheGetError => Self::GetError,
            EventKind::CacheInserted => Self::Inserted,
            EventKind::CacheInsertRejected => Self::InsertRejected,
            EventKind::CacheInsertError => Self::InsertError,
            EventKind::CacheInvalidated => Self::Invalidated,
            EventKind::CacheInvalidateError => Self::InvalidateError,
            EventKind::CacheCleared => Self::Cleared,
            EventKind::CacheClearError => Self::ClearError,
            EventKind::CacheRefreshHit => Self::RefreshHit,
            EventKind::CacheRefreshMiss => Self::RefreshMiss,
            EventKind::CacheRefreshError => Self::RefreshError,
            EventKind::CacheEvicted => Self::Evicted,
            EventKind::CacheComputeSucceeded => Self::ComputeSucceeded,
            EventKind::CacheComputeFailed => Self::ComputeFailed,
            EventKind::CacheComputeReturnedNone => Self::ComputeReturnedNone,
            EventKind::CachePromotionAccepted => Self::PromotionAccepted,
            EventKind::CachePromotionRejected => Self::PromotionRejected,
            EventKind::CachePromotionFailed => Self::PromotionFailed,
            EventKind::CacheRefreshSuppressed => Self::RefreshSuppressed,
            _ => return None,
        })
    }

    /// Returns whether this outcome contributes to hit counts.
    #[must_use]
    pub const fn is_hit(&self) -> bool {
        matches!(self, Self::Hit | Self::RefreshHit)
    }

    /// Returns whether this outcome contributes to miss counts.
    #[must_use]
    pub const fn is_miss(&self) -> bool {
        matches!(self, Self::Miss | Self::Expired | Self::RefreshMiss | Self::ComputeReturnedNone)
    }

    /// Returns whether this outcome contributes to error counts.
    #[must_use]
    pub const fn is_error(&self) -> bool {
        matches!(
            self,
            Self::GetError
                | Self::InsertError
                | Self::InvalidateError
                | Self::ClearError
                | Self::RefreshError
                | Self::ComputeFailed
                | Self::PromotionFailed
        )
    }
}

fn tier_key(payload: EventPayload) -> Option<TierKey> {
    match payload {
        EventPayload::Object(id) => Some(TierKey::new(id, TierRole::Primary)),
        EventPayload::Numeric(value) => Some(TierKey::new(
            value.object_id,
            if value.value == 0 { TierRole::Primary } else { TierRole::Fallback },
        )),
        _ => None,
    }
}

fn tier_summary(operations: &[Operation]) -> TierSummary {
    let mut summary = TierSummary {
        events: u64::try_from(operations.len()).unwrap_or(u64::MAX),
        ..TierSummary::default()
    };
    for operation in operations {
        if operation.outcome.is_hit() {
            summary.hits = summary.hits.saturating_add(1);
        } else if operation.outcome.is_miss() {
            summary.misses = summary.misses.saturating_add(1);
        } else if operation.outcome.is_error() {
            summary.errors = summary.errors.saturating_add(1);
        }
    }
    summary.lookups = summary.hits.saturating_add(summary.misses).saturating_add(summary.errors);
    summary.non_lookup_events = summary.events.saturating_sub(summary.lookups);
    summary
}
