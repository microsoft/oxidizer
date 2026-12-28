// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![forbid(unsafe_code)]
#![cfg_attr(coverage_nightly, feature(coverage_attribute))]

//! Immutable in-memory models for one Seismograph snapshot.
//!
//! > [!IMPORTANT]
//! > This crate is a utility library. Its public API changes frequently.
//! > Do not use it in production services.
//! > Performance is not a focus. Creating a model requires substantial resources.
//!
//! [`Model::from_snapshot`] consumes decoded snapshot data and stores each
//! source event once. The constructor interns ordered stacks and builds thread
//! membership, allocation lifetimes, primitive groups, I/O operations, cache
//! tiers, and thread relationships in one source-event pass. Chronological
//! indexes are built on demand. It also decodes each known runtime and
//! allocator source once.
//! A [`Model`] can represent the complete snapshot or a filtered logical
//! selection. Each model exposes read-only domain data with eager summaries.
//! Filtered models keep the original capture sources and immutable event
//! storage. Their event collections and event-derived domains contain only the
//! selected evidence.
//! Use [`EventCollection::get`] to look up an event by its original capture ID.
//! Event access uses normalized [`std::time::Instant`] values. The
//! [`Capture::instant_anchor`] value is the first retained event instant.
//! The [`runtime`] module owns runtime lifecycle reconstruction. The
//! `seismograph_runtime` crate only records and decodes producer data.
//!
//! Model enums expose `label()` methods with predefined display text.
//! Use [`Label::label`] for recorder event kinds and I/O outcomes.
//! The [`hotspot`] module analyzes retained evidence. Its [`hotspot::Config`]
//! supports Serde and Jiff duration strings for saved analyzer configuration.

pub mod allocations;
mod build;
pub mod cache;
mod call_site;
mod capture;
mod enums;
mod error;
mod events;
pub mod filter;
pub mod heaps;
pub mod hotspot;
pub mod io;
pub mod operations;
pub mod primitives;
pub mod runtime;
mod source;
pub mod task_history;
pub mod threads;

use std::fmt;
use std::sync::{Arc, OnceLock};

pub use call_site::{CallSite, CallSiteKind};
pub use capture::Capture;
pub use enums::Label;
pub use error::Error;
pub use events::{EventCollection, EventId, EventRange, EventRef, EventSummary, StackId};
use filter::{Filter, SelectionSummary};

/// An allocation lifetime or a primitive object address within one capture.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum ObjectIdentity {
    /// A correlated allocation lifetime.
    Allocation(allocations::LifetimeId),
    /// A primitive address. Interpret it within its operation family.
    Address(seismograph::recorder::event::ObjectId),
}

/// An immutable logical model of one decoded snapshot.
///
/// [`Self::from_snapshot`] creates the complete model. [`Self::filter`] creates
/// another model for a selected set of evidence. Clones and filtered models can
/// be stored independently.
#[derive(Clone)]
pub struct Model {
    data: Arc<ModelData>,
}

pub(crate) struct ModelData {
    pub(crate) capture: Capture,
    pub(crate) allocations: Arc<allocations::Model>,
    pub(crate) cache: cache::Model,
    pub(crate) heaps: Arc<heaps::Model>,
    pub(crate) io: io::Model,
    pub(crate) primitives: primitives::Model,
    pub(crate) threads: threads::Model,
    pub(crate) runtime: runtime::Model,
    pub(crate) task_history: Arc<task_history::Model>,
    pub(crate) selection: SelectionSummary,
    pub(crate) runtime_source: Option<seismograph_runtime::snapshot::Snapshot>,
    pub(crate) filter: OnceLock<Arc<filter::Index>>,
}

impl Model {
    /// Builds a complete model from one decoded snapshot.
    ///
    /// The constructor consumes the snapshot so that event payloads, source
    /// bytes, symbols, and metadata do not need a full-input clone.
    ///
    /// # Errors
    ///
    /// Returns an error when a known source is repeated, uses an unsupported
    /// schema, contains malformed data, or conflicts with its source identity.
    pub fn from_snapshot(snapshot: seismograph::snapshot::DecodedSnapshot) -> Result<Self, Error> {
        build::model(snapshot).map(|data| Self { data: Arc::new(data) })
    }

    /// Returns capture data for this logical model.
    ///
    /// Source payloads, stacks, and symbols remain from the original snapshot.
    /// The event collection contains this model's selected events.
    #[must_use]
    pub fn capture(&self) -> &Capture {
        &self.data.capture
    }

    /// Returns the eager allocation domain.
    #[must_use]
    pub fn allocations(&self) -> &allocations::Model {
        &self.data.allocations
    }

    /// Returns the eager cache domain.
    #[must_use]
    pub fn cache(&self) -> &cache::Model {
        &self.data.cache
    }

    /// Returns the eager backend-specific heap inventories.
    ///
    /// Heap inventories are point-in-time source data. Event filters do not
    /// change them.
    #[must_use]
    pub fn heaps(&self) -> &heaps::Model {
        self.data.heaps.as_ref()
    }

    /// Returns the eager I/O domain.
    #[must_use]
    pub fn io(&self) -> &io::Model {
        &self.data.io
    }

    /// Returns the eager primitive domain.
    #[must_use]
    pub fn primitives(&self) -> &primitives::Model {
        &self.data.primitives
    }

    /// Returns the thread model.
    #[must_use]
    pub fn threads(&self) -> &threads::Model {
        &self.data.threads
    }

    /// Returns the eager runtime hierarchy.
    #[must_use]
    pub fn runtime(&self) -> &runtime::Model {
        &self.data.runtime
    }

    /// Returns task-attributed operations and related object histories.
    #[must_use]
    pub fn task_history(&self) -> &task_history::Model {
        &self.data.task_history
    }

    /// Returns filter selection counts for this model.
    #[must_use]
    pub fn selection(&self) -> &SelectionSummary {
        &self.data.selection
    }

    /// Builds an eager immutable model selected by stack provenance.
    ///
    /// The returned model shares source data, stacks, symbols, heap inventories,
    /// and immutable event storage with this model. It rebuilds event-derived
    /// domains from one pass over selected event identities. The original model
    /// does not change.
    /// An active filter selects from the original capture, even if this model
    /// is already filtered. An inactive filter leaves the current selection unchanged.
    ///
    /// # Examples
    ///
    /// ```
    /// use seismograph_model::Model;
    /// use seismograph_model::filter::{Filter, RuntimeStackMode};
    ///
    /// # fn example() -> Result<(), Box<dyn std::error::Error>> {
    /// let model = Model::from_snapshot(Default::default())?;
    /// let filter = Filter::parse("crate:app", "", false, RuntimeStackMode::Event)?;
    /// let selected = model.filter(&filter)?;
    ///
    /// assert!(selected.selection().active);
    /// assert!(!model.selection().active);
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an error if selected retained evidence violates a domain
    /// invariant that the complete model accepted.
    pub fn filter(&self, filter: &Filter) -> Result<Self, Error> {
        if !filter.is_active() {
            return Ok(self.clone());
        }
        build::filtered_model(&self.data, filter).map(|data| Self { data: Arc::new(data) })
    }
}

impl fmt::Debug for Model {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Model").finish_non_exhaustive()
    }
}
