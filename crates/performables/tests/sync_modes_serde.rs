// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Serde contracts for compact blocking and async-capable synchronization.

use performables::sync;
use performables::sync::mutex::Mutex;
use performables_testing::serializer::ValueSerializer;
use serde::de::value::{Error, U64Deserializer};
use serde::{Deserialize, Serialize};

#[test]
fn serde_supports_both_mutex_modes() {
    let synchronous = Mutex::<u64>::deserialize(U64Deserializer::<Error>::new(7)).unwrap();
    let asynchronous = Mutex::<u64, sync::Async>::deserialize(U64Deserializer::<Error>::new(11)).unwrap();

    assert_eq!(
        (
            synchronous.serialize(ValueSerializer).unwrap(),
            asynchronous.serialize(ValueSerializer).unwrap(),
        ),
        ("7".to_owned(), "11".to_owned()),
    );
}
