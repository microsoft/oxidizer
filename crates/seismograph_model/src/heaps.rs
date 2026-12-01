// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Typed snmalloc and Mimalloc heap inventories.
//!
//! Missing source evidence returns `None`. An available source with no owners
//! returns a present backend model with an empty owner collection. Backend
//! meanings remain separate.

use seismograph_rallocator::snapshot::{BackendState, Header, Snapshot};
use seismograph_rallocator::{mimalloc, native};

/// Number of Mimalloc page classes represented by each owner observation.
pub const MIMALLOC_CLASS_COUNT: usize = mimalloc::CLASS_COUNT;

/// Availability summary for allocator backends.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Summary {
    native_available: bool,
    mimalloc_available: bool,
}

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

/// Freshness of one readable owner observation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Freshness {
    /// No readable observation exists.
    Unknown,
    /// The collector inspected an idle native owner.
    IdleInspection,
    /// The observation contributed to this capture round.
    Current,
    /// The observation belongs to an older owner lifetime.
    PreviousLease,
    /// The observation belongs to another recorder session.
    PreviousSession,
    /// The observation belongs to an older requested round.
    PreviousRound,
    /// The observation is newer than this capture boundary.
    NewerThanCapture,
}

/// Native snmalloc observation availability.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum NativeObservationSource {
    /// No readable observation exists.
    Unobserved,
    /// The owner published after an allocator operation.
    Published,
    /// The collector inspected an idle owner.
    IdleInspection,
    /// The publication slot was busy.
    Busy,
    /// Diagnostic storage was unavailable.
    Unavailable,
}

/// Mimalloc observation availability.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum MimallocObservationSource {
    /// No readable observation exists.
    Unobserved,
    /// The owner published synchronized state.
    Published,
    /// The publication slot was busy.
    Busy,
    /// Diagnostic storage was unavailable.
    Unavailable,
}

/// Both optional backend inventories for one capture.
#[derive(Debug)]
pub struct Model {
    summary: Summary,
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
    global: NativeGlobal,
    owners: Box<[NativeOwner]>,
}

/// Native global range state.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NativeGlobal {
    reserved_bytes: u64,
    ranges: NativeRanges,
    pagemap_reserved_bytes: u64,
    local_limit_bytes: u64,
    global_refill_bytes: u64,
}

/// One native range inventory.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NativeRanges {
    counts: Box<[u64]>,
    complete: bool,
    observed_bytes: u128,
}

/// One native owner endpoint.
#[derive(Debug)]
pub struct NativeOwner {
    id: u64,
    generation: u64,
    leased: bool,
    source: NativeObservationSource,
    freshness: Freshness,
    observation: Option<NativeObservation>,
}

/// One readable native owner observation.
#[derive(Debug)]
pub struct NativeObservation {
    generation: u64,
    session_id: u64,
    round: u64,
    thread_id: u64,
    captured_nanos: u64,
    slabs_complete: bool,
    classes: Box<[NativeClass]>,
    large: NativeRanges,
    local: NativeLocal,
    remote: NativeRemote,
}

/// One native small-object class.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NativeClass {
    object_bytes: u64,
    slab_bytes: u64,
    capacity: u64,
    available_slabs: u64,
    empty_slabs: u64,
    observed_slabs: u64,
    fast_nonempty: bool,
}

/// Native owner-local range state.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NativeLocal {
    ranges: NativeRanges,
    metadata: NativeRanges,
    requested_bytes: u64,
}

/// Native remote-return state.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NativeRemote {
    open_rings: u64,
    open_objects: u64,
    outgoing_lists: u64,
    messages: u64,
    message_objects: u64,
    message_bytes: u64,
    complete: bool,
    budget_remaining: u64,
    incoming_front: u64,
    incoming_back: u64,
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
    global: MimallocGlobal,
    owners: Box<[MimallocOwner]>,
}

/// Mimalloc global arena and direct-OS state.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MimallocGlobal {
    arena_count: u64,
    reserved_bytes: u64,
    committed_bytes: u64,
    free_slices: u64,
    pending_purge_slices: u64,
    metadata_bytes: u64,
    os_allocations: u64,
    os_reserved_bytes: u64,
    os_committed_bytes: u64,
    abandoned_pages: Box<[u64]>,
    arenas_complete: bool,
}

/// One Mimalloc heap lifetime.
#[derive(Debug)]
pub struct MimallocOwner {
    id: u64,
    active: bool,
    source: MimallocObservationSource,
    freshness: Freshness,
    observation: Option<MimallocObservation>,
}

/// One readable Mimalloc owner observation.
#[derive(Debug)]
pub struct MimallocObservation {
    session_id: u64,
    round: u64,
    thread_id: u64,
    captured_nanos: u64,
    pages_complete: bool,
    free_lists_complete: bool,
    classes: Box<[MimallocClass]>,
}

/// One Mimalloc page class.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MimallocClass {
    block_bytes: u64,
    page_bytes: u64,
    queued_pages: u64,
    observed_pages: u64,
    reserved_blocks: u64,
    capacity_blocks: u64,
    used_blocks: u64,
    free_blocks: u64,
    local_free_blocks: u64,
    retired_pages: u64,
}

impl Model {
    pub(crate) fn new(native: Option<Snapshot>, mimalloc: Option<Snapshot>) -> Self {
        let native = native.map(NativeHeapModel::from_snapshot);
        let mimalloc = mimalloc.map(MimallocModel::from_snapshot);
        Self {
            summary: Summary {
                native_available: native.is_some(),
                mimalloc_available: mimalloc.is_some(),
            },
            native,
            mimalloc,
        }
    }

    /// Returns backend availability.
    #[must_use]
    pub const fn summary(&self) -> &Summary {
        &self.summary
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

impl Summary {
    /// Returns whether the native snmalloc source was present and valid.
    #[must_use]
    pub const fn native_available(&self) -> bool {
        self.native_available
    }

    /// Returns whether the Mimalloc source was present and valid.
    #[must_use]
    pub const fn mimalloc_available(&self) -> bool {
        self.mimalloc_available
    }
}

impl SourceSummary {
    fn new(header: Header, retained_owners: usize) -> Self {
        Self {
            captured_nanos: header.captured_nanos,
            session_id: header.session_id,
            round: header.round,
            reported_owners: header.owner_count,
            retained_owners: u64::try_from(retained_owners).unwrap_or(u64::MAX),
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
    fn from_snapshot(snapshot: Snapshot) -> Self {
        let Snapshot { header, backend } = snapshot;
        let BackendState::Snmalloc(state) = backend else {
            unreachable!("source validation selects only snmalloc state")
        };
        let snapshot = native::Snapshot::from((header, state));
        let owners = snapshot
            .owners
            .iter()
            .map(|owner| NativeOwner::new(owner, &snapshot))
            .collect::<Vec<_>>();
        let current_owners = owners.iter().filter(|owner| owner.freshness == Freshness::Current).count();
        let stale_owners = owners
            .iter()
            .filter(|owner| !matches!(owner.freshness, Freshness::Unknown | Freshness::IdleInspection | Freshness::Current))
            .count();
        let summary = NativeHeapSummary {
            source: SourceSummary {
                captured_nanos: snapshot.captured_nanos,
                session_id: snapshot.session_id,
                round: snapshot.round,
                reported_owners: snapshot.owner_count,
                retained_owners: u64::try_from(owners.len()).unwrap_or(u64::MAX),
                owners_complete: snapshot.owners_complete,
                publication_enabled: snapshot.publication_enabled,
            },
            leased_owners: count(&snapshot.owners, |owner| owner.leased),
            observed_owners: count(&snapshot.owners, |owner| owner.observation.is_some()),
            current_owners: u64::try_from(current_owners).unwrap_or(u64::MAX),
            stale_owners: u64::try_from(stale_owners).unwrap_or(u64::MAX),
            busy_owners: count(&snapshot.owners, |owner| owner.source == native::ObservationSource::Busy),
            unavailable_owners: count(&snapshot.owners, |owner| owner.source == native::ObservationSource::Unavailable),
            reserved_bytes: snapshot.global.reserved_bytes,
            pagemap_reserved_bytes: snapshot.global.pagemap_reserved_bytes,
            cached_range_bytes: snapshot.global.ranges.observed_bytes(),
        };
        Self {
            summary,
            global: NativeGlobal::from(&snapshot.global),
            owners: owners.into_boxed_slice(),
        }
    }

    /// Returns the native inventory summary.
    #[must_use]
    pub const fn summary(&self) -> &NativeHeapSummary {
        &self.summary
    }

    /// Returns global native state.
    #[must_use]
    pub const fn global(&self) -> &NativeGlobal {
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

impl NativeGlobal {
    fn from(global: &native::GlobalState) -> Self {
        Self {
            reserved_bytes: global.reserved_bytes,
            ranges: NativeRanges::from(&global.ranges),
            pagemap_reserved_bytes: global.pagemap_reserved_bytes,
            local_limit_bytes: global.local_limit_bytes,
            global_refill_bytes: global.global_refill_bytes,
        }
    }

    /// Returns cumulative native reservation bytes.
    #[must_use]
    pub const fn reserved_bytes(&self) -> u64 {
        self.reserved_bytes
    }

    /// Returns global cached ranges.
    #[must_use]
    pub const fn ranges(&self) -> &NativeRanges {
        &self.ranges
    }

    /// Returns pagemap virtual reservation bytes.
    #[must_use]
    pub const fn pagemap_reserved_bytes(&self) -> u64 {
        self.pagemap_reserved_bytes
    }

    /// Returns the native local growth boundary.
    #[must_use]
    pub const fn local_limit_bytes(&self) -> u64 {
        self.local_limit_bytes
    }

    /// Returns the native global refill ceiling.
    #[must_use]
    pub const fn global_refill_bytes(&self) -> u64 {
        self.global_refill_bytes
    }
}

impl NativeRanges {
    fn from(ranges: &native::Ranges) -> Self {
        Self {
            counts: ranges.counts.into(),
            complete: ranges.complete,
            observed_bytes: ranges.observed_bytes(),
        }
    }

    /// Returns counts indexed by base-two size exponent.
    #[must_use]
    pub fn counts(&self) -> &[u64] {
        &self.counts
    }

    /// Returns whether the bounded walk retained all ranges.
    #[must_use]
    pub const fn complete(&self) -> bool {
        self.complete
    }

    /// Returns observed class-rounded range capacity.
    #[must_use]
    pub const fn observed_bytes(&self) -> u128 {
        self.observed_bytes
    }
}

impl NativeOwner {
    fn new(owner: &native::Owner, snapshot: &native::Snapshot) -> Self {
        Self {
            id: owner.id,
            generation: owner.generation,
            leased: owner.leased,
            source: native_source(owner.source),
            freshness: freshness(owner.freshness(snapshot)),
            observation: owner.observation.as_ref().map(NativeObservation::from),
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
    pub const fn source(&self) -> &NativeObservationSource {
        &self.source
    }

    /// Returns observation freshness.
    #[must_use]
    pub const fn freshness(&self) -> &Freshness {
        &self.freshness
    }

    /// Returns readable owner state when available.
    #[must_use]
    pub const fn observation(&self) -> Option<&NativeObservation> {
        self.observation.as_ref()
    }
}

impl From<&native::Observation> for NativeObservation {
    fn from(observation: &native::Observation) -> Self {
        Self {
            generation: observation.generation,
            session_id: observation.session_id,
            round: observation.round,
            thread_id: observation.thread_id,
            captured_nanos: observation.captured_nanos,
            slabs_complete: observation.slabs_complete,
            classes: observation
                .classes
                .iter()
                .map(NativeClass::from)
                .collect::<Vec<_>>()
                .into_boxed_slice(),
            large: NativeRanges::from(&observation.large),
            local: NativeLocal {
                ranges: NativeRanges::from(&observation.local.ranges),
                metadata: NativeRanges::from(&observation.local.metadata),
                requested_bytes: observation.local.requested_bytes,
            },
            remote: NativeRemote::from(&observation.remote),
        }
    }
}

impl NativeObservation {
    /// Returns the lease generation.
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// Returns the recorder session identity.
    #[must_use]
    pub const fn session_id(&self) -> u64 {
        self.session_id
    }

    /// Returns the observation round.
    #[must_use]
    pub const fn round(&self) -> u64 {
        self.round
    }

    /// Returns the contributing recorder thread.
    #[must_use]
    pub const fn thread_id(&self) -> u64 {
        self.thread_id
    }

    /// Returns the process-relative observation time.
    #[must_use]
    pub const fn captured_nanos(&self) -> u64 {
        self.captured_nanos
    }

    /// Returns whether the slab walk was complete.
    #[must_use]
    pub const fn slabs_complete(&self) -> bool {
        self.slabs_complete
    }

    /// Returns direct small-object class records.
    #[must_use]
    pub fn classes(&self) -> &[NativeClass] {
        &self.classes
    }

    /// Returns outstanding large ranges.
    #[must_use]
    pub const fn large(&self) -> &NativeRanges {
        &self.large
    }

    /// Returns owner-local native state.
    #[must_use]
    pub const fn local(&self) -> &NativeLocal {
        &self.local
    }

    /// Returns remote-return state.
    #[must_use]
    pub const fn remote(&self) -> &NativeRemote {
        &self.remote
    }
}

impl From<&native::ClassState> for NativeClass {
    fn from(class: &native::ClassState) -> Self {
        Self {
            object_bytes: class.object_bytes,
            slab_bytes: class.slab_bytes,
            capacity: class.capacity,
            available_slabs: class.available_slabs,
            empty_slabs: class.empty_slabs,
            observed_slabs: class.observed_slabs,
            fast_nonempty: class.fast_nonempty,
        }
    }
}

impl NativeClass {
    /// Returns rounded object bytes.
    #[must_use]
    pub const fn object_bytes(&self) -> u64 {
        self.object_bytes
    }

    /// Returns backing slab bytes.
    #[must_use]
    pub const fn slab_bytes(&self) -> u64 {
        self.slab_bytes
    }

    /// Returns object capacity per slab.
    #[must_use]
    pub const fn capacity(&self) -> u64 {
        self.capacity
    }

    /// Returns slabs in the available list.
    #[must_use]
    pub const fn available_slabs(&self) -> u64 {
        self.available_slabs
    }

    /// Returns empty reusable slabs.
    #[must_use]
    pub const fn empty_slabs(&self) -> u64 {
        self.empty_slabs
    }

    /// Returns observed slabs.
    #[must_use]
    pub const fn observed_slabs(&self) -> u64 {
        self.observed_slabs
    }

    /// Returns whether the fast list contains an object.
    #[must_use]
    pub const fn fast_nonempty(&self) -> bool {
        self.fast_nonempty
    }
}

impl NativeLocal {
    /// Returns reusable object ranges.
    #[must_use]
    pub const fn ranges(&self) -> &NativeRanges {
        &self.ranges
    }

    /// Returns reusable metadata ranges.
    #[must_use]
    pub const fn metadata(&self) -> &NativeRanges {
        &self.metadata
    }

    /// Returns cumulative local refill request bytes.
    #[must_use]
    pub const fn requested_bytes(&self) -> u64 {
        self.requested_bytes
    }
}

impl NativeRemote {
    fn from(remote: &native::RemoteState) -> Self {
        Self {
            open_rings: remote.open_rings,
            open_objects: remote.open_objects,
            outgoing_lists: remote.outgoing_lists,
            messages: remote.messages,
            message_objects: remote.message_objects,
            message_bytes: remote.message_bytes,
            complete: remote.complete,
            budget_remaining: remote.budget_remaining,
            incoming_front: remote.incoming_front,
            incoming_back: remote.incoming_back,
        }
    }

    /// Returns nonempty outgoing rings.
    #[must_use]
    pub const fn open_rings(&self) -> u64 {
        self.open_rings
    }

    /// Returns objects retained in outgoing rings.
    #[must_use]
    pub const fn open_objects(&self) -> u64 {
        self.open_objects
    }

    /// Returns nonempty outgoing message lists.
    #[must_use]
    pub const fn outgoing_lists(&self) -> u64 {
        self.outgoing_lists
    }

    /// Returns observed outgoing messages.
    #[must_use]
    pub const fn messages(&self) -> u64 {
        self.messages
    }

    /// Returns objects in observed messages.
    #[must_use]
    pub const fn message_objects(&self) -> u64 {
        self.message_objects
    }

    /// Returns class-rounded bytes in observed messages.
    #[must_use]
    pub const fn message_bytes(&self) -> u64 {
        self.message_bytes
    }

    /// Returns whether outgoing-list walks were complete.
    #[must_use]
    pub const fn complete(&self) -> bool {
        self.complete
    }

    /// Returns the remaining batching budget.
    #[must_use]
    pub const fn budget_remaining(&self) -> u64 {
        self.budget_remaining
    }

    /// Returns the observed incoming front address.
    #[must_use]
    pub const fn incoming_front(&self) -> u64 {
        self.incoming_front
    }

    /// Returns the observed incoming back address.
    #[must_use]
    pub const fn incoming_back(&self) -> u64 {
        self.incoming_back
    }
}

impl MimallocModel {
    fn from_snapshot(snapshot: Snapshot) -> Self {
        let Snapshot { header, backend } = snapshot;
        let BackendState::Mimalloc(state) = backend else {
            unreachable!("source validation selects only Mimalloc state")
        };
        let owners = state
            .owners
            .iter()
            .map(|owner| MimallocOwner::new(owner, &header))
            .collect::<Vec<_>>();
        let active_owners = count(&state.owners, |owner| owner.active);
        let summary = MimallocSummary {
            source: SourceSummary::new(header, owners.len()),
            active_owners,
            exited_owners: u64::try_from(owners.len()).unwrap_or(u64::MAX).saturating_sub(active_owners),
            current_owners: count(&state.owners, |owner| owner.freshness(&header) == native::Freshness::Current),
            busy_owners: count(&state.owners, |owner| owner.source == mimalloc::ObservationSource::Busy),
            unobserved_owners: count(&state.owners, |owner| owner.source == mimalloc::ObservationSource::Unobserved),
            unavailable_owners: count(&state.owners, |owner| owner.source == mimalloc::ObservationSource::Unavailable),
            os_reserved_bytes: u128::from(state.global.reserved_bytes) + u128::from(state.global.os_reserved_bytes),
        };
        Self {
            summary,
            global: MimallocGlobal::from(&state.global),
            owners: owners.into_boxed_slice(),
        }
    }

    /// Returns the Mimalloc inventory summary.
    #[must_use]
    pub const fn summary(&self) -> &MimallocSummary {
        &self.summary
    }

    /// Returns global Mimalloc state.
    #[must_use]
    pub const fn global(&self) -> &MimallocGlobal {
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

impl MimallocGlobal {
    fn from(global: &mimalloc::GlobalState) -> Self {
        Self {
            arena_count: global.arena_count,
            reserved_bytes: global.reserved_bytes,
            committed_bytes: global.committed_bytes,
            free_slices: global.free_slices,
            pending_purge_slices: global.pending_purge_slices,
            metadata_bytes: global.metadata_bytes,
            os_allocations: global.os_allocations,
            os_reserved_bytes: global.os_reserved_bytes,
            os_committed_bytes: global.os_committed_bytes,
            abandoned_pages: global.abandoned_pages.into(),
            arenas_complete: global.arenas_complete,
        }
    }

    /// Returns observed arena count.
    #[must_use]
    pub const fn arena_count(&self) -> u64 {
        self.arena_count
    }

    /// Returns arena reservation bytes.
    #[must_use]
    pub const fn reserved_bytes(&self) -> u64 {
        self.reserved_bytes
    }

    /// Returns allocator-tracked arena commitment.
    #[must_use]
    pub const fn committed_bytes(&self) -> u64 {
        self.committed_bytes
    }

    /// Returns free arena slices.
    #[must_use]
    pub const fn free_slices(&self) -> u64 {
        self.free_slices
    }

    /// Returns slices that await a purge attempt.
    #[must_use]
    pub const fn pending_purge_slices(&self) -> u64 {
        self.pending_purge_slices
    }

    /// Returns reserved arena metadata bytes.
    #[must_use]
    pub const fn metadata_bytes(&self) -> u64 {
        self.metadata_bytes
    }

    /// Returns direct-OS allocation count.
    #[must_use]
    pub const fn os_allocations(&self) -> u64 {
        self.os_allocations
    }

    /// Returns direct-OS reservation bytes.
    #[must_use]
    pub const fn os_reserved_bytes(&self) -> u64 {
        self.os_reserved_bytes
    }

    /// Returns direct-OS committed data bytes.
    #[must_use]
    pub const fn os_committed_bytes(&self) -> u64 {
        self.os_committed_bytes
    }

    /// Returns abandoned-page index counts by class.
    #[must_use]
    pub fn abandoned_pages(&self) -> &[u64] {
        &self.abandoned_pages
    }

    /// Returns whether the bounded arena scan was complete.
    #[must_use]
    pub const fn arenas_complete(&self) -> bool {
        self.arenas_complete
    }
}

impl MimallocOwner {
    fn new(owner: &mimalloc::Owner, header: &Header) -> Self {
        Self {
            id: owner.id,
            active: owner.active,
            source: mimalloc_source(owner.source),
            freshness: freshness(owner.freshness(header)),
            observation: owner.observation.as_ref().map(MimallocObservation::from),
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
    pub const fn source(&self) -> &MimallocObservationSource {
        &self.source
    }

    /// Returns observation freshness.
    #[must_use]
    pub const fn freshness(&self) -> &Freshness {
        &self.freshness
    }

    /// Returns readable owner state when available.
    #[must_use]
    pub const fn observation(&self) -> Option<&MimallocObservation> {
        self.observation.as_ref()
    }
}

impl From<&mimalloc::Observation> for MimallocObservation {
    fn from(observation: &mimalloc::Observation) -> Self {
        Self {
            session_id: observation.session_id,
            round: observation.round,
            thread_id: observation.thread_id,
            captured_nanos: observation.captured_nanos,
            pages_complete: observation.pages_complete,
            free_lists_complete: observation.free_lists_complete,
            classes: observation
                .classes
                .iter()
                .map(MimallocClass::from)
                .collect::<Vec<_>>()
                .into_boxed_slice(),
        }
    }
}

impl MimallocObservation {
    /// Returns the recorder session identity.
    #[must_use]
    pub const fn session_id(&self) -> u64 {
        self.session_id
    }

    /// Returns the observation round.
    #[must_use]
    pub const fn round(&self) -> u64 {
        self.round
    }

    /// Returns the contributing recorder thread.
    #[must_use]
    pub const fn thread_id(&self) -> u64 {
        self.thread_id
    }

    /// Returns the process-relative observation time.
    #[must_use]
    pub const fn captured_nanos(&self) -> u64 {
        self.captured_nanos
    }

    /// Returns whether the page walk was complete.
    #[must_use]
    pub const fn pages_complete(&self) -> bool {
        self.pages_complete
    }

    /// Returns whether free-list walks were complete.
    #[must_use]
    pub const fn free_lists_complete(&self) -> bool {
        self.free_lists_complete
    }

    /// Returns direct page-class records.
    #[must_use]
    pub fn classes(&self) -> &[MimallocClass] {
        &self.classes
    }
}

impl From<&mimalloc::ClassState> for MimallocClass {
    fn from(class: &mimalloc::ClassState) -> Self {
        Self {
            block_bytes: class.block_bytes,
            page_bytes: class.page_bytes,
            queued_pages: class.queued_pages,
            observed_pages: class.observed_pages,
            reserved_blocks: class.reserved_blocks,
            capacity_blocks: class.capacity_blocks,
            used_blocks: class.used_blocks,
            free_blocks: class.free_blocks,
            local_free_blocks: class.local_free_blocks,
            retired_pages: class.retired_pages,
        }
    }
}

impl MimallocClass {
    /// Returns rounded block bytes, or zero for variable-sized pages.
    #[must_use]
    pub const fn block_bytes(&self) -> u64 {
        self.block_bytes
    }

    /// Returns ordinary backing page bytes.
    #[must_use]
    pub const fn page_bytes(&self) -> u64 {
        self.page_bytes
    }

    /// Returns queued pages.
    #[must_use]
    pub const fn queued_pages(&self) -> u64 {
        self.queued_pages
    }

    /// Returns pages visited by the bounded observation.
    #[must_use]
    pub const fn observed_pages(&self) -> u64 {
        self.observed_pages
    }

    /// Returns block slots, including uninitialized slots.
    #[must_use]
    pub const fn reserved_blocks(&self) -> u64 {
        self.reserved_blocks
    }

    /// Returns initialized block capacity.
    #[must_use]
    pub const fn capacity_blocks(&self) -> u64 {
        self.capacity_blocks
    }

    /// Returns owner-accounted used blocks.
    #[must_use]
    pub const fn used_blocks(&self) -> u64 {
        self.used_blocks
    }

    /// Returns observed allocation-ready free blocks.
    #[must_use]
    pub const fn free_blocks(&self) -> u64 {
        self.free_blocks
    }

    /// Returns observed locally deferred free blocks.
    #[must_use]
    pub const fn local_free_blocks(&self) -> u64 {
        self.local_free_blocks
    }

    /// Returns pages with an active retirement countdown.
    #[must_use]
    pub const fn retired_pages(&self) -> u64 {
        self.retired_pages
    }
}

fn freshness(value: native::Freshness) -> Freshness {
    match value {
        native::Freshness::Unknown => Freshness::Unknown,
        native::Freshness::IdleInspection => Freshness::IdleInspection,
        native::Freshness::Current => Freshness::Current,
        native::Freshness::PreviousLease => Freshness::PreviousLease,
        native::Freshness::PreviousSession => Freshness::PreviousSession,
        native::Freshness::PreviousRound => Freshness::PreviousRound,
        native::Freshness::NewerThanCapture => Freshness::NewerThanCapture,
    }
}

fn native_source(value: native::ObservationSource) -> NativeObservationSource {
    match value {
        native::ObservationSource::Unobserved => NativeObservationSource::Unobserved,
        native::ObservationSource::Published => NativeObservationSource::Published,
        native::ObservationSource::IdleInspection => NativeObservationSource::IdleInspection,
        native::ObservationSource::Busy => NativeObservationSource::Busy,
        native::ObservationSource::Unavailable => NativeObservationSource::Unavailable,
    }
}

fn mimalloc_source(value: mimalloc::ObservationSource) -> MimallocObservationSource {
    match value {
        mimalloc::ObservationSource::Unobserved => MimallocObservationSource::Unobserved,
        mimalloc::ObservationSource::Published => MimallocObservationSource::Published,
        mimalloc::ObservationSource::Busy => MimallocObservationSource::Busy,
        mimalloc::ObservationSource::Unavailable => MimallocObservationSource::Unavailable,
    }
}

fn count<T>(values: &[T], mut predicate: impl FnMut(&T) -> bool) -> u64 {
    values
        .iter()
        .filter(|value| predicate(value))
        .fold(0_u64, |total, _| total.saturating_add(1))
}
