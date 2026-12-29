// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

/// Defines the shared in-memory HTTP header fixture used by integration targets.
///
/// Each target gets its own fixture type, while this macro keeps the source and
/// sink semantics consistent across the separately compiled test binaries.
#[macro_export]
macro_rules! define_test_map {
    () => {
        /// In-memory header source and sink for this integration test target.
        ///
        /// The targets compile this fixture independently, while this shared
        /// definition keeps their replacement, append, and removal semantics
        /// consistent.
        #[derive(Default)]
        pub(crate) struct TestMap(
            pub(crate) ::std::collections::HashMap<::http_headers::FieldName, ::std::vec::Vec<::http_headers::FieldValue>>,
        );

        impl TestMap {
            pub(crate) fn get_all(&self, name: &::http_headers::FieldName) -> &[::http_headers::FieldValue] {
                self.0.get(name).map_or(&[], ::std::vec::Vec::as_slice)
            }
        }

        impl ::http_headers::source::FieldSource for TestMap {
            fn lines(&self, name: &'static ::http_headers::FieldName) -> Option<::http_headers::source::FieldLines<'_>> {
                ::http_headers::source::FieldLines::from_slice(name, self.get_all(name))
            }
        }

        impl ::http_headers::sink::FieldSink for TestMap {
            fn set_values(
                &mut self,
                name: &'static ::http_headers::FieldName,
                values: ::http_headers::sink::EncodedValues,
            ) -> ::std::result::Result<(), ::http_headers::sink::InsertError> {
                if values.is_empty() {
                    self.0.remove(name);
                } else {
                    self.0.insert(name.clone(), values.into_iter().collect());
                }
                ::std::result::Result::Ok(())
            }

            fn append_values(
                &mut self,
                name: &'static ::http_headers::FieldName,
                values: ::http_headers::sink::EncodedValues,
            ) -> ::std::result::Result<(), ::http_headers::sink::InsertError> {
                self.0.entry(name.clone()).or_default().extend(values);
                ::std::result::Result::Ok(())
            }

            fn remove_values(&mut self, name: &'static ::http_headers::FieldName) {
                self.0.remove(name);
            }
        }
    };
}
