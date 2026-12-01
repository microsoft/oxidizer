// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![forbid(unsafe_code)]
#![cfg_attr(coverage_nightly, feature(coverage_attribute))]

//! Immutable in-memory models for one Seismograph snapshot.
//!
//! [`Model::from_snapshot`] consumes decoded snapshot data and stores each
//! source event once. The constructor interns ordered stacks, builds thread
//! membership, allocation lifetimes, primitive groups, I/O operations, cache
//! tiers, thread relationships, and chronological indexes in one source-event
//! pass. It also decodes each known runtime and allocator source once. The
//! returned model and its [`View`] expose read-only domain data with eager
//! summaries.
//! Event access uses normalized [`std::time::Instant`] values. The
//! [`Capture::instant_anchor`] value is the first retained event instant.
//! The [`runtime`] module owns runtime lifecycle reconstruction. The
//! `seismograph_runtime` crate only records and decodes producer data.

pub mod allocations;
mod build;
pub mod cache;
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
use std::sync::Arc;

pub use capture::{Capture, CaptureSummary};
pub use enums::EnumExt;
pub use error::Error;
pub use events::{EventCollection, EventId, EventRange, EventRef, EventSummary, StackId};
pub use filter::{Filter, Match, ParseError as FilterParseError, RuntimeStackMode, SelectionCounts, SelectionSummary, StackProvenance};

/// A complete immutable model of one decoded snapshot.
pub struct Model {
    data: Arc<ModelData>,
}

/// An owned read-only handle to one complete model.
///
/// A view shares immutable storage with its originating [`Model`]. It does not
/// borrow the model and can be stored independently.
#[derive(Clone)]
pub struct View {
    data: Arc<ModelData>,
}

/// Diagnostics produced while the model resolves retained source evidence.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Diagnostics {
    runtime: runtime::Diagnostics,
}

impl Diagnostics {
    pub(crate) fn new(runtime: runtime::Diagnostics) -> Self {
        Self { runtime }
    }

    /// Returns diagnostics from runtime lifecycle reconstruction.
    #[must_use]
    pub fn runtime(&self) -> &runtime::Diagnostics {
        &self.runtime
    }
}

pub(crate) struct ModelData {
    pub(crate) summary: CaptureSummary,
    pub(crate) capture: Capture,
    pub(crate) allocations: allocations::Model,
    pub(crate) cache: cache::Model,
    pub(crate) heaps: Arc<heaps::Model>,
    pub(crate) io: io::Model,
    pub(crate) primitives: primitives::Model,
    pub(crate) threads: threads::Model,
    pub(crate) runtime: runtime::Model,
    pub(crate) task_history: task_history::Model,
    pub(crate) diagnostics: Diagnostics,
    pub(crate) selection: SelectionSummary,
    pub(crate) filter: Arc<filter::Index>,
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

    /// Returns the capture-wide summary.
    #[must_use]
    pub fn summary(&self) -> &CaptureSummary {
        &self.data.summary
    }

    /// Returns the lossless retained capture data.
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

    /// Returns model-construction diagnostics.
    #[must_use]
    pub fn diagnostics(&self) -> &Diagnostics {
        &self.data.diagnostics
    }

    /// Creates an owned view that shares this model's immutable storage.
    #[must_use]
    pub fn view(&self) -> View {
        View {
            data: Arc::clone(&self.data),
        }
    }

    /// Builds an eager immutable view selected by stack provenance.
    ///
    /// The view shares raw capture storage with this model. It rebuilds all
    /// event-derived domains from one pass over selected event identities.
    ///
    /// # Errors
    ///
    /// Returns an error if selected retained evidence violates a domain
    /// invariant that the complete model accepted.
    pub fn filter(&self, filter: &Filter) -> Result<View, Error> {
        if !filter.is_active() {
            return Ok(self.view());
        }
        build::view(&self.data, filter).map(|data| View { data: Arc::new(data) })
    }
}

impl View {
    /// Returns the capture-wide summary.
    #[must_use]
    pub fn summary(&self) -> &CaptureSummary {
        &self.data.summary
    }

    /// Returns the lossless retained capture data.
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

    /// Returns model-construction diagnostics.
    #[must_use]
    pub fn diagnostics(&self) -> &Diagnostics {
        &self.data.diagnostics
    }

    /// Returns filter selection counts for this view.
    #[must_use]
    pub fn selection(&self) -> &SelectionSummary {
        &self.data.selection
    }
}

impl fmt::Debug for Model {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Model").finish_non_exhaustive()
    }
}

impl fmt::Debug for View {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("View").finish_non_exhaustive()
    }
}
