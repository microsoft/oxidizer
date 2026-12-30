// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Public surface contracts that require `std`.

use std::collections::HashSet;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};
use std::thread;

use static_assertions::{assert_impl_all, assert_not_impl_any};
use thread_aware_core::__private::v1::{new_numa_node, new_owner, new_thread};
use thread_aware_core::{Thread, ThreadAware};

assert_not_impl_any!(HashSet<i32>: ThreadAware);
assert_impl_all!(SocketAddr: ThreadAware);
assert_impl_all!(SocketAddrV4: ThreadAware);
assert_impl_all!(SocketAddrV6: ThreadAware);

fn hash_of<T>(value: &T) -> u64
where
    T: Hash,
{
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

fn sample_threads() -> [Thread; 2] {
    let owner = new_owner();
    let id = thread::current().id();

    [
        new_thread(owner.clone(), id, new_numa_node(0)),
        new_thread(owner, id, new_numa_node(1)),
    ]
}

fn assert_relocation_is_noop<T>(mut value: T, source: Option<&Thread>, destination: &Thread)
where
    T: ThreadAware + Clone + PartialEq + std::fmt::Debug,
{
    let original = value.clone();

    value.relocate(source, destination);

    assert_eq!(value, original);
}

#[test]
fn with_std_every_component_takes_part_in_equality() {
    let id = thread::current().id();
    let owner = new_owner();
    let numa_node = new_numa_node(0);
    let mine = new_thread(owner.clone(), id, numa_node.clone());

    assert_eq!(mine.owner(), &owner);
    assert_eq!(mine.id(), id);
    assert_eq!(mine.numa_node(), &numa_node);
    assert_eq!(mine.clone(), mine);
    assert_eq!(mine, new_thread(owner.clone(), id, numa_node.clone()));
    assert_eq!(hash_of(&mine), hash_of(&new_thread(owner.clone(), id, numa_node.clone())));

    assert_ne!(mine, new_thread(new_owner(), id, numa_node.clone()), "the owner counts");
    assert_ne!(mine, new_thread(owner.clone(), id, new_numa_node(1)), "the NUMA node counts");

    let elsewhere = thread::spawn(move || new_thread(owner, thread::current().id(), numa_node))
        .join()
        .unwrap();

    assert_ne!(mine, elsewhere, "the thread id counts");
}

#[test]
fn socket_address_types_are_unchanged_by_relocation() {
    let threads = sample_threads();
    let source = &threads[0];
    let destination = &threads[1];
    let ipv4 = SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, 1), 443);
    let ipv6 = SocketAddrV6::new(Ipv6Addr::LOCALHOST, 8443, 7, 11);

    assert_relocation_is_noop(ipv4, Some(source), destination);
    assert_relocation_is_noop(SocketAddr::V4(ipv4), Some(source), destination);
    assert_relocation_is_noop(ipv6, Some(source), destination);
    assert_relocation_is_noop(SocketAddr::V6(ipv6), Some(source), destination);
}
