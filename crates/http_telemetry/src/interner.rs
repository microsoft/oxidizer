// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! The store of the text that the client and the server layers keep from their setup and from the updates of their
//! configuration: field names, media types and data classes.

use std::collections::BTreeSet;

use data_privacy::DataClass;
use parking_lot::Mutex;

/// Each text stays in memory until the process ends, so this set must get only text from the setup of a layer or from
/// an update of its configuration, never data from a request.
static INTERNED: Mutex<BTreeSet<&'static str>> = Mutex::new(BTreeSet::new());

pub(crate) fn intern(name: &str) -> &'static str {
    let mut interned = INTERNED.lock();
    if let Some(name) = interned.get(name) {
        return name;
    }
    let name: &'static str = String::from(name).leak();
    interned.insert(name);
    name
}

pub(crate) fn intern_data_class(data_class: &DataClass) -> DataClass {
    DataClass::new(intern(data_class.taxonomy()), intern(data_class.name()))
}

#[cfg(test)]
pub(crate) fn is_interned(text: &str) -> bool {
    INTERNED.lock().contains(text)
}

#[cfg(test)]
mod tests {
    use std::ptr;

    use super::*;

    #[test]
    fn intern_reuses_storage_for_equal_names() {
        let first = intern("http.request.header.x-intern-test");
        let second = intern(&String::from("http.request.header.x-intern-test"));

        assert!(ptr::eq(first, second));
    }
}
