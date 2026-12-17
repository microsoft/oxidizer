// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! In-memory protobuf fixtures shared by the build module's unit tests.

use std::collections::BTreeMap;

use protox::file::{File, FileResolver, GoogleFileResolver};
use protox::{Compiler, Error};

/// Resolves test files, checked-in annotation protos, and embedded well-known types.
struct InMemoryResolver {
    files: BTreeMap<String, String>,
    well_known: GoogleFileResolver,
}

impl InMemoryResolver {
    /// Adds the checked-in annotation files to the caller's synthetic source files.
    fn new(files: &[(&str, &str)]) -> Self {
        let mut all_files = BTreeMap::new();
        all_files.insert(
            "google/api/annotations.proto".to_owned(),
            include_str!("../../tests/proto/google/api/annotations.proto").to_owned(),
        );
        all_files.insert(
            "google/api/http.proto".to_owned(),
            include_str!("../../tests/proto/google/api/http.proto").to_owned(),
        );
        all_files.extend(files.iter().map(|(name, source)| ((*name).to_owned(), (*source).to_owned())));

        Self {
            files: all_files,
            well_known: GoogleFileResolver::new(),
        }
    }
}

impl FileResolver for InMemoryResolver {
    fn open_file(&self, name: &str) -> Result<File, Error> {
        if let Some(source) = self.files.get(name) {
            return File::from_source(name, source);
        }

        self.well_known.open_file(name)
    }
}

/// Compiles synthetic protobuf files entirely in memory, retaining source information.
pub(super) fn compile_files(files: &[(&str, &str)]) -> Vec<u8> {
    let mut compiler = Compiler::with_file_resolver(InMemoryResolver::new(files));
    compiler.include_imports(true);
    compiler.include_source_info(true);
    for (name, _) in files {
        compiler.open_file(name).expect("test proto compiles");
    }
    compiler.encode_file_descriptor_set()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg_attr(
        miri,
        ignore = "protox schema compilation exceeds the Miri duration budget; native and cargo careful runs cover the compiler-backed resolver"
    )]
    #[test]
    #[cfg_attr(
        miri,
        ignore = "rest_over_grpc build-time tests are excluded from Miri per docs/runtime-analysis.md and remain covered by native tests and cargo careful"
    )]
    fn resolver_rejects_unknown_imports() {
        let resolver = InMemoryResolver::new(&[]);
        assert!(resolver.open_file("unknown.proto").unwrap_err().is_file_not_found());
    }
}
