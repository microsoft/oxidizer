// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! `compile_fds` output checks with in-memory protobuf fixtures.

#![allow(clippy::unwrap_used, reason = "test fixtures must fail immediately")]

use std::collections::BTreeMap;
use std::fs::read_to_string;

use protox::file::{File, FileResolver, GoogleFileResolver};
use protox::{Compiler, Error};
use rest_over_grpc::build::compile_fds;

struct InMemoryResolver {
    files: BTreeMap<String, String>,
    well_known: GoogleFileResolver,
}

impl InMemoryResolver {
    fn new(files: &[(&str, &str)]) -> Self {
        let mut all_files = BTreeMap::new();
        all_files.insert(
            "google/api/annotations.proto".to_owned(),
            include_str!("proto/google/api/annotations.proto").to_owned(),
        );
        all_files.insert(
            "google/api/http.proto".to_owned(),
            include_str!("proto/google/api/http.proto").to_owned(),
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

fn compile(source: &str) -> Vec<u8> {
    let mut compiler = Compiler::with_file_resolver(InMemoryResolver::new(&[("test.proto", source)]));
    compiler.include_imports(true);
    compiler.include_source_info(true);
    compiler.open_file("test.proto").unwrap();
    compiler.encode_file_descriptor_set()
}

#[test]
#[cfg_attr(miri, ignore = "host filesystem output is unsupported under Miri")]
fn compile_fds_writes_module_and_transcoder_files() {
    let descriptor = compile(
        r#"
            syntax = "proto3";
            package compilefds;
            import "google/api/annotations.proto";
            message GetReq { string name = 1; }
            message GetResp { string value = 1; }
            service OneShot {
                rpc Get(GetReq) returns (GetResp) {
                    option (google.api.http) = { get: "/v1/{name}" };
                }
            }
        "#,
    );
    let output = tempfile::tempdir().unwrap();

    compile_fds(&descriptor, output.path()).unwrap();

    let generated_path = output.path().join("compilefds.rest.rs");
    assert!(generated_path.exists());
    assert!(output.path().join("transcoder.rest.rs").exists());
    let written = read_to_string(generated_path).unwrap();
    assert!(written.contains("trait OneShot"));
}
