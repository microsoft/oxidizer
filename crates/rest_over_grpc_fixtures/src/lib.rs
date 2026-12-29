// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! In-memory protobuf fixtures shared by the generator and public API tests.

#![forbid(unsafe_code)]

use std::collections::HashMap;

use protox::file::{File, FileResolver, GoogleFileResolver};

struct Sources(HashMap<String, String>);

impl FileResolver for Sources {
    fn open_file(&self, name: &str) -> Result<File, protox::Error> {
        match self.0.get(name) {
            Some(source) => File::from_source(name, source),
            None => GoogleFileResolver::new().open_file(name),
        }
    }
}

/// Compiles named proto sources. Optional `google.api.http` defaults never replace supplied files.
///
/// # Panics
///
/// Panics if a test supplies invalid protobuf source or an unresolved import.
#[must_use]
pub fn compile_files(files: &[(&str, &str)], include_annotations: bool) -> Vec<u8> {
    let mut sources: HashMap<_, _> = files.iter().map(|&(name, source)| (name.to_owned(), source.to_owned())).collect();
    if include_annotations {
        sources
            .entry("google/api/annotations.proto".into())
            .or_insert_with(|| include_str!("../proto/google/api/annotations.proto").into());
        sources
            .entry("google/api/http.proto".into())
            .or_insert_with(|| include_str!("../proto/google/api/http.proto").into());
    }
    let mut compiler = protox::Compiler::with_file_resolver(Sources(sources));
    compiler.include_imports(true).include_source_info(true);
    for (name, _) in files {
        compiler
            .open_file(name)
            .expect("test fixtures must provide valid proto sources and all imports");
    }
    compiler.encode_file_descriptor_set()
}
