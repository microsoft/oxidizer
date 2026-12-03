// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Typed snmalloc and Mimalloc heap inventories.
//!
//! Missing source evidence returns `None`. An available source with no owners
//! returns a present backend model with an empty owner collection. Backend
//! meanings remain separate.
//!
//! Owners and observations are model wrappers. They add precomputed freshness
//! and typed recorder threads. Leaf state uses the producer types from
//! [`seismograph_rallocator::native`] and [`seismograph_rallocator::mimalloc`]
//! without copies of their fields.

use seismograph::recorder::thread::ThreadId;
use seismograph_rallocator::snapshot::Header;
use seismograph_rallocator::{mimalloc, native, snmalloc};

/// Shared source boundary metadata.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SourceSummary {
    captured_nanos: u64,
    session_id: u64,
    round: u64,
    reported_owners: u64,
    retained_owners: u64,
    owners_complete: bool,
    publication_enabled: bool,
}

/// Both optional backend inventories for one capture.
#[derive(Debug)]
pub struct Model {
    native: Option<NativeHeapModel>,
    mimalloc: Option<MimallocModel>,
}

/// Summary of one native snmalloc inventory.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NativeHeapSummary {
    source: SourceSummary,
    leased_owners: u64,
    observed_owners: u64,
    current_owners: u64,
    stale_owners: u64,
    busy_owners: u64,
    unavailable_owners: u64,
    reserved_bytes: u64,
    pagemap_reserved_bytes: u64,
    cached_range_bytes: u128,
}

/// Native snmalloc inventory.
#[derive(Debug)]
pub struct NativeHeapModel {
    summary: NativeHeapSummary,
    global: native::GlobalState,
    owners: Box<[NativeOwner]>,
}

/// One native owner endpoint.
#[derive(Debug)]
pub struct NativeOwner {
    id: u64,
    generation: u64,
    leased: bool,
    source: native::ObservationSource,
    freshness: native::Freshness,
    observation: Option<NativeObservation>,
}

/// One readable native owner observation.
#[derive(Debug)]
pub struct NativeObservation {
    observation: Box<native::Observation>,
}

/// Summary of one Mimalloc inventory.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MimallocSummary {
    source: SourceSummary,
    active_owners: u64,
    exited_owners: u64,
    current_owners: u64,
    busy_owners: u64,
    unobserved_owners: u64,
    unavailable_owners: u64,
    os_reserved_bytes: u128,
}

/// Mimalloc inventory.
#[derive(Debug)]
pub struct MimallocModel {
    summary: MimallocSummary,
    global: mimalloc::GlobalState,
    owners: Box<[MimallocOwner]>,
}

/// One Mimalloc heap lifetime.
#[derive(Debug)]
pub struct MimallocOwner {
    id: u64,
    active: bool,
    source: mimalloc::ObservationSource,
    freshness: native::Freshness,
    observation: Option<MimallocObservation>,
}

/// One readable Mimalloc owner observation.
#[derive(Debug)]
pub struct MimallocObservation {
    observation: Box<mimalloc::Observation>,
}

impl Model {
    pub(crate) fn new(native: Option<(Header, snmalloc::State)>, mimalloc: Option<(Header, mimalloc::State)>) -> Self {
        Self {
            native: native.map(|(header, state)| NativeHeapModel::from_snapshot(header, state)),
            mimalloc: mimalloc.map(|(header, state)| MimallocModel::from_snapshot(header, &state)),
        }
    }

    /// Returns the native snmalloc inventory when its source was present.
    #[must_use]
    pub const fn native(&self) -> Option<&NativeHeapModel> {
        self.native.as_ref()
    }

    /// Returns the Mimalloc inventory when its source was present.
    #[must_use]
    pub const fn mimalloc(&self) -> Option<&MimallocModel> {
        self.mimalloc.as_ref()
    }
}

impl SourceSummary {
    fn new(header: Header, retained_owners: usize) -> Self {
        Self {
            captured_nanos: header.captured_nanos,
            session_id: header.session_id,
            round: header.round,
            reported_owners: header.owner_count,
            retained_owners: u64::try_from(retained_owners).unwrap_or(
                // #[gamma::skip(expr.decrement, tag = "unreachable", reason = "usize is at most 64 bits on every Rust target, so this conversion fallback cannot execute.")]
                u64::MAX,
            ),
            owners_complete: header.owners_complete,
            publication_enabled: header.publication_enabled,
        }
    }

    /// Returns the process-relative capture time.
    #[must_use]
    pub const fn captured_nanos(&self) -> u64 {
        self.captured_nanos
    }

    /// Returns the recorder session identity.
    #[must_use]
    pub const fn session_id(&self) -> u64 {
        self.session_id
    }

    /// Returns the requested observation round.
    #[must_use]
    pub const fn round(&self) -> u64 {
        self.round
    }

    /// Returns the producer-reported owner count.
    #[must_use]
    pub const fn reported_owners(&self) -> u64 {
        self.reported_owners
    }

    /// Returns retained owner records.
    #[must_use]
    pub const fn retained_owners(&self) -> u64 {
        self.retained_owners
    }

    /// Returns whether all owner records were retained.
    #[must_use]
    pub const fn owners_complete(&self) -> bool {
        self.owners_complete
    }

    /// Returns whether owner publication was enabled.
    #[must_use]
    pub const fn publication_enabled(&self) -> bool {
        self.publication_enabled
    }
}

impl NativeHeapModel {
    fn from_snapshot(header: Header, state: snmalloc::State) -> Self {
        let snapshot = native::Snapshot::from((header, state));
        let owners = snapshot
            .owners
            .iter()
            .map(|owner| NativeOwner::new(owner, &snapshot))
            .collect::<Box<[_]>>();
        let summary = NativeHeapSummary {
            source: SourceSummary::new(header, owners.len()),
            leased_owners: count(&owners, |owner| owner.leased),
            observed_owners: count(&owners, |owner| owner.observation.is_some()),
            current_owners: count(&owners, |owner| owner.freshness == native::Freshness::Current),
            stale_owners: count(&owners, |owner| {
                !matches!(
                    owner.freshness,
                    native::Freshness::Unknown | native::Freshness::IdleInspection | native::Freshness::Current
                )
            }),
            busy_owners: count(&owners, |owner| owner.source == native::ObservationSource::Busy),
            unavailable_owners: count(&owners, |owner| owner.source == native::ObservationSource::Unavailable),
            reserved_bytes: snapshot.global.reserved_bytes,
            pagemap_reserved_bytes: snapshot.global.pagemap_reserved_bytes,
            cached_range_bytes: snapshot.global.ranges.observed_bytes(),
        };
        Self {
            summary,
            global: snapshot.global,
            owners,
        }
    }

    /// Returns the native inventory summary.
    #[must_use]
    pub const fn summary(&self) -> &NativeHeapSummary {
        &self.summary
    }

    /// Returns global native state.
    #[must_use]
    pub const fn global(&self) -> &native::GlobalState {
        &self.global
    }

    /// Returns native owners in source order.
    #[must_use]
    pub fn owners(&self) -> &[NativeOwner] {
        &self.owners
    }
}

impl NativeHeapSummary {
    /// Returns shared source metadata.
    #[must_use]
    pub const fn source(&self) -> &SourceSummary {
        &self.source
    }

    /// Returns owners with a current lease.
    #[must_use]
    pub const fn leased_owners(&self) -> u64 {
        self.leased_owners
    }

    /// Returns owners with any readable observation.
    #[must_use]
    pub const fn observed_owners(&self) -> u64 {
        self.observed_owners
    }

    /// Returns owners that contributed to this round.
    #[must_use]
    pub const fn current_owners(&self) -> u64 {
        self.current_owners
    }

    /// Returns owners with stale readable evidence.
    #[must_use]
    pub const fn stale_owners(&self) -> u64 {
        self.stale_owners
    }

    /// Returns owners whose publication slot was busy.
    #[must_use]
    pub const fn busy_owners(&self) -> u64 {
        self.busy_owners
    }

    /// Returns owners without diagnostic storage.
    #[must_use]
    pub const fn unavailable_owners(&self) -> u64 {
        self.unavailable_owners
    }

    /// Returns cumulative native reservation bytes.
    #[must_use]
    pub const fn reserved_bytes(&self) -> u64 {
        self.reserved_bytes
    }

    /// Returns pagemap virtual reservation bytes.
    #[must_use]
    pub const fn pagemap_reserved_bytes(&self) -> u64 {
        self.pagemap_reserved_bytes
    }

    /// Returns observed global cached range capacity.
    #[must_use]
    pub const fn cached_range_bytes(&self) -> u128 {
        self.cached_range_bytes
    }
}

impl NativeOwner {
    fn new(owner: &native::Owner, snapshot: &native::Snapshot) -> Self {
        Self {
            id: owner.id,
            generation: owner.generation,
            leased: owner.leased,
            source: owner.source,
            freshness: owner.freshness(snapshot),
            observation: owner.observation.map(|observation| NativeObservation {
                observation: Box::new(observation),
            }),
        }
    }

    /// Returns the persistent endpoint identity.
    #[must_use]
    pub const fn id(&self) -> u64 {
        self.id
    }

    /// Returns the lease generation.
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// Returns whether a thread holds this endpoint.
    #[must_use]
    pub const fn leased(&self) -> bool {
        self.leased
    }

    /// Returns observation availability.
    #[must_use]
    pub const fn source(&self) -> native::ObservationSource {
        self.source
    }

    /// Returns observation freshness at this capture.
    #[must_use]
    pub const fn freshness(&self) -> native::Freshness {
        self.freshness
    }

    /// Returns readable owner state when available.
    #[must_use]
    pub const fn observation(&self) -> Option<&NativeObservation> {
        self.observation.as_ref()
    }
}

impl NativeObservation {
    /// Returns the lease generation.
    #[must_use]
    pub fn generation(&self) -> u64 {
        self.observation.generation
    }

    /// Returns the recorder session identity.
    #[must_use]
    pub fn session_id(&self) -> u64 {
        self.observation.session_id
    }

    /// Returns the observation round.
    #[must_use]
    pub fn round(&self) -> u64 {
        self.observation.round
    }

    /// Returns the contributing recorder thread.
    ///
    /// Returns `None` when the collector inspected an idle owner.
    #[must_use]
    pub fn thread_id(&self) -> Option<ThreadId> {
        recorder_thread(self.observation.thread_id)
    }

    /// Returns the process-relative observation time.
    #[must_use]
    pub fn captured_nanos(&self) -> u64 {
        self.observation.captured_nanos
    }

    /// Returns whether the slab walk was complete.
    #[must_use]
    pub fn slabs_complete(&self) -> bool {
        self.observation.slabs_complete
    }

    /// Returns small-object class state, indexed by size class.
    #[must_use]
    pub fn classes(&self) -> &[native::ClassState] {
        &self.observation.classes
    }

    /// Returns outstanding large ranges.
    #[must_use]
    pub fn large(&self) -> &native::Ranges {
        &self.observation.large
    }

    /// Returns owner-local range caches and growth state.
    #[must_use]
    pub fn local(&self) -> &native::LocalState {
        &self.observation.local
    }

    /// Returns remote-return state.
    #[must_use]
    pub fn remote(&self) -> &native::RemoteState {
        &self.observation.remote
    }
}

impl MimallocModel {
    fn from_snapshot(header: Header, state: &mimalloc::State) -> Self {
        let owners = state
            .owners
            .iter()
            .map(|owner| MimallocOwner::new(owner, &header))
            .collect::<Box<[_]>>();
        let active_owners = count(&owners, |owner| owner.active);
        let summary = MimallocSummary {
            source: SourceSummary::new(header, owners.len()),
            active_owners,
            exited_owners: u64::try_from(owners.len())
                .unwrap_or(
                    // #[gamma::skip(expr.decrement, tag = "unreachable", reason = "usize is at most 64 bits on every Rust target, so this conversion fallback cannot execute.")]
                    u64::MAX,
                )
                .saturating_sub(active_owners),
            current_owners: count(&owners, |owner| owner.freshness == native::Freshness::Current),
            busy_owners: count(&owners, |owner| owner.source == mimalloc::ObservationSource::Busy),
            unobserved_owners: count(&owners, |owner| owner.source == mimalloc::ObservationSource::Unobserved),
            unavailable_owners: count(&owners, |owner| owner.source == mimalloc::ObservationSource::Unavailable),
            os_reserved_bytes: u128::from(state.global.reserved_bytes) + u128::from(state.global.os_reserved_bytes),
        };
        Self {
            summary,
            global: state.global,
            owners,
        }
    }

    /// Returns the Mimalloc inventory summary.
    #[must_use]
    pub const fn summary(&self) -> &MimallocSummary {
        &self.summary
    }

    /// Returns global Mimalloc arena and direct-OS state.
    #[must_use]
    pub const fn global(&self) -> &mimalloc::GlobalState {
        &self.global
    }

    /// Returns heap owners in source order.
    #[must_use]
    pub fn owners(&self) -> &[MimallocOwner] {
        &self.owners
    }
}

impl MimallocSummary {
    /// Returns shared source metadata.
    #[must_use]
    pub const fn source(&self) -> &SourceSummary {
        &self.source
    }

    /// Returns active heap owners.
    #[must_use]
    pub const fn active_owners(&self) -> u64 {
        self.active_owners
    }

    /// Returns exited heap owners.
    #[must_use]
    pub const fn exited_owners(&self) -> u64 {
        self.exited_owners
    }

    /// Returns owners that contributed to this round.
    #[must_use]
    pub const fn current_owners(&self) -> u64 {
        self.current_owners
    }

    /// Returns busy publication slots.
    #[must_use]
    pub const fn busy_owners(&self) -> u64 {
        self.busy_owners
    }

    /// Returns owners without readable state.
    #[must_use]
    pub const fn unobserved_owners(&self) -> u64 {
        self.unobserved_owners
    }

    /// Returns owners without diagnostic storage.
    #[must_use]
    pub const fn unavailable_owners(&self) -> u64 {
        self.unavailable_owners
    }

    /// Returns arena plus direct-OS virtual reservation bytes.
    #[must_use]
    pub const fn os_reserved_bytes(&self) -> u128 {
        self.os_reserved_bytes
    }
}

impl MimallocOwner {
    fn new(owner: &mimalloc::Owner, header: &Header) -> Self {
        Self {
            id: owner.id,
            active: owner.active,
            source: owner.source,
            freshness: owner.freshness(header),
            observation: owner.observation.map(|observation| MimallocObservation {
                observation: Box::new(observation),
            }),
        }
    }

    /// Returns the stable heap identity.
    #[must_use]
    pub const fn id(&self) -> u64 {
        self.id
    }

    /// Returns whether heap cleanup has not completed.
    #[must_use]
    pub const fn active(&self) -> bool {
        self.active
    }

    /// Returns observation availability.
    #[must_use]
    pub const fn source(&self) -> mimalloc::ObservationSource {
        self.source
    }

    /// Returns observation freshness at this capture.
    ///
    /// An exited owner with a readable copy reports
    /// [`native::Freshness::PreviousLease`].
    #[must_use]
    pub const fn freshness(&self) -> native::Freshness {
        self.freshness
    }

    /// Returns readable owner state when available.
    #[must_use]
    pub const fn observation(&self) -> Option<&MimallocObservation> {
        self.observation.as_ref()
    }
}

impl MimallocObservation {
    /// Returns the recorder session identity.
    #[must_use]
    pub fn session_id(&self) -> u64 {
        self.observation.session_id
    }

    /// Returns the observation round.
    #[must_use]
    pub fn round(&self) -> u64 {
        self.observation.round
    }

    /// Returns the contributing recorder thread, when the producer recorded one.
    #[must_use]
    pub fn thread_id(&self) -> Option<ThreadId> {
        recorder_thread(self.observation.thread_id)
    }

    /// Returns the process-relative observation time.
    #[must_use]
    pub fn captured_nanos(&self) -> u64 {
        self.observation.captured_nanos
    }

    /// Returns whether the page walk was complete.
    #[must_use]
    pub fn pages_complete(&self) -> bool {
        self.observation.pages_complete
    }

    /// Returns whether free-list walks were complete.
    #[must_use]
    pub fn free_lists_complete(&self) -> bool {
        self.observation.free_lists_complete
    }

    /// Returns owner-local page state, indexed by page bin.
    #[must_use]
    pub fn classes(&self) -> &[mimalloc::ClassState] {
        &self.observation.classes
    }
}

// Producers store zero when no recorder thread contributed. Recorder thread
// identities start at one.
const fn recorder_thread(value: u64) -> Option<ThreadId> {
    if value == 0 { None } else { Some(ThreadId::new(value)) }
}

fn count<T>(values: &[T], mut predicate: impl FnMut(&T) -> bool) -> u64 {
    values
        .iter()
        .filter(|value| predicate(value))
        .fold(0_u64, |total, _| total.saturating_add(1))
}
