// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Serde contracts for synchronization ownership wrappers.

use performables::arc::Arc;
use performables::sync::{self, mutex};
use performables_testing::serializer::ValueSerializer;
use serde::de::value::{Error as ValueError, U64Deserializer};
use serde::{Deserialize, Serialize};

type Mutex<T> = mutex::Mutex<T, sync::Async>;
#[test]
fn arc_and_mutex_serde_delegate_to_their_values() {
    let arc = Arc::new(42_u64);
    let mutex = Mutex::new(String::from("value"));
    let decoded = Mutex::<u64>::deserialize(U64Deserializer::<ValueError>::new(17)).unwrap();

    assert_eq!(
        (
            arc.serialize(ValueSerializer).unwrap(),
            mutex.serialize(ValueSerializer).unwrap(),
            decoded.into_inner(),
        ),
        ("42".to_owned(), "value".to_owned(), 17),
    );
}
