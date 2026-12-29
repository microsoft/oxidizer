// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Test helpers for relocating thread-aware values.

use std::sync::OnceLock;
use std::thread::{self, ThreadId};

use crate::{Thread, ThreadAware, ThreadBuilder};

static SOURCE_THREAD_ID: OnceLock<ThreadId> = OnceLock::new();
static THREAD_BUILDER: OnceLock<ThreadBuilder> = OnceLock::new();

/// Relocates a value between synthetic runtime thread coordinates.
///
/// The source uses one process-wide thread ID, while the destination uses the
/// thread ID captured when the fixture is constructed. Ordinary fixtures share
/// one process-wide owner. This keeps repeated relocation tests cheap while
/// still providing distinct thread coordinates.
#[derive(Debug)]
pub struct Relocator {
    source: Thread,
    destination: Thread,
    destination_numa_node: u32,
    include_source: bool,
}

impl Relocator {
    /// Creates a relocation between two threads on the same NUMA node.
    #[must_use]
    pub fn between_threads() -> Self {
        Self::new(0, 0)
    }

    /// Creates a relocation between threads on different NUMA nodes.
    #[must_use]
    pub fn between_numa_nodes() -> Self {
        Self::new(0, 1)
    }

    /// Controls whether relocation receives the source coordinate.
    #[must_use]
    pub fn source(mut self, include_source: bool) -> Self {
        self.include_source = include_source;
        self
    }

    /// Uses an owner distinct from the source for the destination coordinate.
    #[must_use]
    pub fn different_owner(mut self) -> Self {
        self.destination = ThreadBuilder::default()
            .with_numa_node(self.destination_numa_node)
            .build(self.destination.id());
        self
    }

    /// Relocates `value` and returns the source and destination coordinates.
    #[must_use]
    pub fn relocate<T: ThreadAware + ?Sized>(&self, value: &mut T) -> (Option<Thread>, Thread) {
        let source = self.include_source.then(|| self.source.clone());
        value.relocate(source.as_ref(), &self.destination);
        (source, self.destination.clone())
    }

    // #[gamma::skip(parameter.default_shadow, reason = "Both callers pass source_numa_node = 0, which is already its default value.")]
    fn new(source_numa_node: u32, destination_numa_node: u32) -> Self {
        let builder = THREAD_BUILDER.get_or_init(ThreadBuilder::default);
        Self {
            source: builder.clone().with_numa_node(source_numa_node).build(Self::source_thread_id()),
            destination: builder.clone().with_numa_node(destination_numa_node).build(thread::current().id()),
            destination_numa_node,
            include_source: true,
        }
    }

    fn source_thread_id() -> ThreadId {
        *SOURCE_THREAD_ID.get_or_init(|| {
            thread::spawn(|| thread::current().id())
                .join()
                .expect("source thread only reads its own ID and cannot panic")
        })
    }
}
