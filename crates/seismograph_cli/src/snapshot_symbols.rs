// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::collections::BTreeMap;

use seismograph_rallocator::callers::{AddressLookup, AddressLookupFields};

pub(crate) fn merge(allocator: Vec<AddressLookup>, shared: Vec<seismograph::snapshot::Symbol>) -> Vec<AddressLookup> {
    let mut lookups = shared
        .into_iter()
        .map(|lookup| {
            let fields = AddressLookupFields {
                address: lookup.address.get(),
                symbol: lookup.name,
                filename: lookup.filename,
                line: lookup.line,
                column: lookup.column,
            };
            (fields.address, AddressLookup::from_fields(fields))
        })
        .collect::<BTreeMap<_, _>>();
    // Source-specific names take precedence. Keep each location from one lookup.
    for lookup in allocator {
        if let Some(previous) = lookups.get_mut(&lookup.address) {
            previous.symbol = lookup.symbol.or_else(|| previous.symbol.take());
            if lookup.filename.is_some() {
                previous.filename = lookup.filename;
                previous.line = lookup.line;
                previous.column = lookup.column;
            }
        } else {
            lookups.insert(lookup.address, lookup);
        }
    }
    lookups.into_values().collect()
}

#[cfg(test)]
mod tests {
    use seismograph::recorder::event::Address;
    use seismograph::snapshot::Symbol;

    use super::*;

    #[test]
    fn merge_keeps_addresses_known_only_to_the_allocator() {
        let allocator = AddressLookup::from_fields(AddressLookupFields {
            address: 16,
            symbol: Some("allocator::allocate".into()),
            filename: None,
            line: None,
            column: None,
        });

        assert_eq!(merge(vec![allocator.clone()], Vec::new()), [allocator]);
    }

    #[test]
    fn an_allocator_name_without_a_file_keeps_the_shared_location() {
        let allocator = AddressLookup::from_fields(AddressLookupFields {
            address: 16,
            symbol: Some("allocator::allocate".into()),
            filename: None,
            line: None,
            column: None,
        });
        let shared = Symbol::new(Address::new(16)).filename("shared.rs").line(24).column(3);

        assert_eq!(
            merge(vec![allocator], vec![shared]),
            [AddressLookup::from_fields(AddressLookupFields {
                address: 16,
                symbol: Some("allocator::allocate".into()),
                filename: Some("shared.rs".into()),
                line: Some(24),
                column: Some(3),
            })]
        );
    }

    #[test]
    fn a_source_filename_without_coordinates_clears_the_previous_coordinates() {
        let allocator = AddressLookup::from_fields(AddressLookupFields {
            address: 16,
            symbol: Some("allocator::name".into()),
            filename: Some("new.rs".into()),
            line: None,
            column: None,
        });
        let shared = {
            let mut updated = Symbol::new(Address::new(16));
            updated.name = Some("application::allocate".into());
            updated.filename = Some("old.rs".into());
            updated.line = Some(100);
            updated.column = Some(4);
            updated
        };

        assert_eq!(
            merge(vec![allocator], vec![shared]),
            vec![AddressLookup::from_fields(AddressLookupFields {
                address: 16,
                symbol: Some("allocator::name".into()),
                filename: Some("new.rs".into()),
                line: None,
                column: None,
            })]
        );
    }
}
