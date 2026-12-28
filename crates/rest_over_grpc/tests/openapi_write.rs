// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Build API output checks with in-memory protobuf fixtures.

#![allow(clippy::unwrap_used, reason = "test fixtures must fail immediately")]

use std::collections::BTreeMap;
use std::fs::read_to_string;

use protox::file::{File, FileResolver, GoogleFileResolver};
use protox::{Compiler, Error};
use rest_over_grpc::build::{DescriptorOptions, Generator, OpenApiInfo, ServiceDefinition};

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
fn write_merges_openapi_specs_for_services_sharing_a_module() {
    let descriptor = compile(
        r#"
            syntax = "proto3";
            package multi;
            import "google/api/annotations.proto";
            message AReq { string a = 1; }
            message AResp { string va = 1; }
            message BReq { string b = 1; }
            message BResp { string vb = 1; }
            service Alpha {
                rpc GetA(AReq) returns (AResp) {
                    option (google.api.http) = { get: "/v1/alpha/{a}" };
                }
            }
            service Beta {
                rpc GetB(BReq) returns (BResp) {
                    option (google.api.http) = { get: "/v1/beta/{b}" };
                }
            }
        "#,
    );
    let definitions = ServiceDefinition::from_fds(&descriptor, &DescriptorOptions::new()).unwrap();
    let mut generator = Generator::builder()
        .emit_openapi_spec(Some(OpenApiInfo::new("Multi", "v1")))
        .build();
    generator.add_all(definitions);
    let output = tempfile::tempdir().unwrap();

    generator.write(output.path()).unwrap();

    let spec: serde_json::Value = serde_json::from_str(&read_to_string(output.path().join("multi.openapi.json")).unwrap()).unwrap();
    assert!(spec["paths"]["/v1/alpha/{a}"]["get"].is_object());
    assert!(spec["paths"]["/v1/beta/{b}"]["get"].is_object());
}
