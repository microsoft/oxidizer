// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Relocation forwarding and async closure formatting.

use std::sync::{Arc, Mutex};

use thread_aware::closure::{async_closure, async_closure_mut, async_closure_once, closure, closure_mut, closure_once};
use thread_aware::{Relocator, Thread, ThreadAware, ThreadBuilder};

type Visit = (Option<Thread>, Thread);

#[cfg(test)]
struct Tracker(Arc<Mutex<Vec<Visit>>>);

#[cfg(test)]
impl ThreadAware for Tracker {
    fn relocate(&mut self, source: Option<&Thread>, destination: &Thread) {
        self.0.lock().unwrap().push((source.cloned(), destination.clone()));
    }
}

#[test]
fn all_closure_kinds_forward_original_source() {
    let builder = ThreadBuilder::default();
    let id = std::thread::current().id();
    let source = builder.clone().with_numa_node(7).build(id);
    let destination = builder.with_numa_node(11).build(id);
    let visits = Arc::new(Mutex::new(Vec::new()));
    let tracker = || Tracker(Arc::clone(&visits));
    let mut closures: Vec<Box<dyn ThreadAware>> = vec![
        Box::new(closure(tracker(), |_| ())),
        Box::new(closure_once(tracker(), |_| ())),
        Box::new(closure_mut(tracker(), |_| ())),
        Box::new(async_closure(tracker(), |_| Box::pin(async {}))),
        Box::new(async_closure_once(tracker(), |_| Box::pin(async {}))),
        Box::new(async_closure_mut(tracker(), |_| Box::pin(async {}))),
    ];
    for value in &mut closures {
        value.relocate(Some(&source), &destination);
    }
    assert_eq!(*visits.lock().unwrap(), vec![(Some(source), destination); 6]);
}

#[test]
fn thread_builder_preserves_numa_node_identities() {
    let id = std::thread::current().id();
    let builder = ThreadBuilder::default();
    let default = builder.build(id);
    let zero = builder.clone().with_numa_node(0).build(id);
    let seven = builder.clone().with_numa_node(7).build(id);
    let maximum = builder.with_numa_node(u32::MAX).build(id);

    assert_eq!(default.numa_node(), zero.numa_node());
    assert_ne!(zero.numa_node(), seven.numa_node());
    assert_ne!(seven.numa_node(), maximum.numa_node());
}

#[test]
fn async_closures_preserve_their_captured_data() {
    let shared = async_closure(13, |x| Box::pin(async move { *x }));
    let once = async_closure_once(17, |x| Box::pin(async move { x }));
    let mut mutable = async_closure_mut(19, |x| Box::pin(async move { *x }));
    assert!(!format!("{shared:?}").is_empty());
    assert!(!format!("{once:?}").is_empty());
    assert!(!format!("{mutable:?}").is_empty());
    assert_eq!(futures::executor::block_on(shared.call()), 13);
    assert_eq!(futures::executor::block_on(once.call_once()), 17);
    assert_eq!(futures::executor::block_on(mutable.call_mut()), 19);
}

#[cfg(feature = "test-utils")]
#[test]
fn relocator_uses_node_one_and_reenables_source() {
    let builder = ThreadBuilder::default();
    let id = std::thread::current().id();
    let expected_source = builder.clone().with_numa_node(0).build(id);
    let expected_destination = builder.with_numa_node(1).build(id);
    let relocator = thread_aware::Relocator::between_numa_nodes().source(false).source(true);
    let (source, destination) = relocator.relocate(&mut ());
    assert_eq!(source.unwrap().numa_node(), expected_source.numa_node());
    assert_eq!(destination.numa_node(), expected_destination.numa_node());
}

#[derive(Debug)]
struct Relocation {
    had_source: bool,
    crossed_numa_nodes: bool,
}

impl ThreadAware for Relocation {
    fn relocate(&mut self, source: Option<&Thread>, destination: &Thread) {
        self.had_source = source.is_some();
        self.crossed_numa_nodes = source.is_some_and(|source| source.numa_node() != destination.numa_node());
    }
}

#[test]
fn between_threads_uses_distinct_threads_on_the_same_numa_node() {
    let mut relocation = Relocation {
        had_source: false,
        crossed_numa_nodes: true,
    };
    let (source, destination) = Relocator::between_threads().relocate(&mut relocation);
    let source = source.unwrap();

    assert!(relocation.had_source);
    assert!(!relocation.crossed_numa_nodes);
    assert_ne!(source.id(), destination.id());
    assert_eq!(source.owner(), destination.owner());
    assert_eq!(source.numa_node(), destination.numa_node());
}

#[test]
fn between_numa_nodes_uses_distinct_numa_nodes() {
    let mut relocation = Relocation {
        had_source: false,
        crossed_numa_nodes: false,
    };
    let (source, destination) = Relocator::between_numa_nodes().relocate(&mut relocation);
    let source = source.unwrap();

    assert!(relocation.had_source);
    assert!(relocation.crossed_numa_nodes);
    assert_ne!(source.id(), destination.id());
    assert_eq!(source.owner(), destination.owner());
    assert_ne!(source.numa_node(), destination.numa_node());
}

#[test]
fn source_false_passes_no_source_coordinate() {
    let mut relocation = Relocation {
        had_source: true,
        crossed_numa_nodes: true,
    };
    let (source, destination) = Relocator::between_threads().source(false).relocate(&mut relocation);

    assert!(!relocation.had_source);
    assert!(!relocation.crossed_numa_nodes);
    assert!(source.is_none());
    assert_eq!(destination.id(), std::thread::current().id());
}

#[test]
fn relocator_can_be_reused() {
    let relocator = Relocator::between_threads();
    let mut first = Relocation {
        had_source: false,
        crossed_numa_nodes: true,
    };
    let mut second = Relocation {
        had_source: false,
        crossed_numa_nodes: true,
    };

    let first_coordinates = relocator.relocate(&mut first);
    let second_coordinates = relocator.relocate(&mut second);

    assert_eq!(first_coordinates, second_coordinates);
}

#[test]
fn separate_relocators_share_owner() {
    let (first_source, first_destination) = Relocator::between_threads().relocate(&mut ());
    let (second_source, second_destination) = Relocator::between_numa_nodes().relocate(&mut ());

    assert_eq!(first_source.unwrap().owner(), second_source.unwrap().owner());
    assert_eq!(first_destination.owner(), second_destination.owner());
}

#[test]
fn different_owner_uses_a_distinct_destination_owner() {
    let mut relocation = Relocation {
        had_source: false,
        crossed_numa_nodes: true,
    };

    let (source, destination) = Relocator::between_threads().different_owner().relocate(&mut relocation);

    assert_ne!(source.unwrap().owner(), destination.owner());
}
