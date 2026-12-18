// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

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

#[expect(clippy::unwrap_used, reason = "invalid proto fixtures must fail the test")]
pub(super) fn compile_files(files: &[(&str, &str)], include_annotations: bool) -> Vec<u8> {
    let mut sources: HashMap<_, _> = files.iter().map(|&(name, source)| (name.to_owned(), source.to_owned())).collect();
    if include_annotations {
        sources.insert(
            "google/api/annotations.proto".into(),
            include_str!("../proto/google/api/annotations.proto").into(),
        );
        sources.insert(
            "google/api/http.proto".into(),
            include_str!("../proto/google/api/http.proto").into(),
        );
    }
    let mut compiler = protox::Compiler::with_file_resolver(Sources(sources));
    compiler.include_imports(true).include_source_info(true);
    for (name, _) in files {
        compiler.open_file(name).unwrap();
    }
    compiler.encode_file_descriptor_set()
}
