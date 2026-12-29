// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Tests the public surface from outside the crate's test build.
//!
//! Unit tests compile the library with `cfg(test)`, which enables each
//! `cfg(any(test, feature = "std"))` item. They always see the three-field `Thread`. This test
//! links the library as a normal dependency. With `--no-default-features`, it sees the `no_std`
//! shape.

use std::borrow::Cow;
use std::collections::BTreeSet;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::panic::{RefUnwindSafe, UnwindSafe};
use std::sync::Arc;

use static_assertions::{assert_impl_all, assert_not_impl_any, assert_obj_safe};
use thread_aware_core::__private::v1::{new_numa_node, new_owner};
use thread_aware_core::{NumaNode, Owner, Thread, ThreadAware};

assert_impl_all!(Thread: Clone, Eq, Send, Sync, Unpin, UnwindSafe, RefUnwindSafe);
assert_not_impl_any!(Thread: Copy);
assert_impl_all!(Owner: Clone, Eq, Send, Sync, Unpin, UnwindSafe, RefUnwindSafe);
assert_impl_all!(NumaNode: Clone, Eq, Send, Sync, Unpin, UnwindSafe, RefUnwindSafe);
assert_not_impl_any!(NumaNode: Copy);
assert_obj_safe!(ThreadAware);
assert_impl_all!(&'static str: ThreadAware);
assert_not_impl_any!(&'static i32: ThreadAware);
assert_not_impl_any!(BTreeSet<i32>: ThreadAware);
assert_not_impl_any!(Cow<'static, str>: ThreadAware);
assert_not_impl_any!(Arc<i32>: ThreadAware);

fn hash_of<T>(value: &T) -> u64
where
    T: Hash,
{
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

#[test]
fn owners_keep_their_identity() {
    let first = new_owner();
    let second = new_owner();

    assert_ne!(first, second, "each owner takes its own identity");
    assert_eq!(first, first, "an owner equals itself");
    assert_eq!(first, first.clone(), "a clone keeps the same identity");
    assert_eq!(hash_of(&first), hash_of(&first.clone()), "a clone must hash like its owner");
}

#[test]
fn numa_nodes_compare_and_hash_by_value() {
    assert_eq!(new_numa_node(3), new_numa_node(3));
    assert_ne!(new_numa_node(3), new_numa_node(4));
    assert_eq!(
        hash_of(&new_numa_node(3)),
        hash_of(&new_numa_node(3)),
        "equal nodes must hash equally"
    );
}

/// Without `std`, equality and hashing use only the owner and NUMA node. A consumer cannot
/// construct `Thread` in this mode, so the test uses size to make sure that the thread id is
/// absent.
#[cfg(not(feature = "std"))]
#[test]
fn without_std_a_thread_carries_no_thread_id() {
    let align = align_of::<Thread>();
    let expected = (size_of::<Owner>() + size_of::<NumaNode>()).div_ceil(align) * align;

    assert_eq!(
        size_of::<Thread>(),
        expected,
        "the no_std coordinate contains only its owner and NUMA node"
    );
}
