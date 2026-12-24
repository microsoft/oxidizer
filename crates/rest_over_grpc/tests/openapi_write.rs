// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Disk-backed output checks for the build API.

#![allow(clippy::unwrap_used, reason = "test fixtures must fail immediately")]

use std::fs::{read_to_string, write};
use std::path::PathBuf;

use protox::Compiler;
use rest_over_grpc::build::{DescriptorOptions, Generator, OpenApiInfo, ServiceDefinition};

fn compile(source: &str) -> Vec<u8> {
    let fixture = tempfile::tempdir().unwrap();
    write(fixture.path().join("test.proto"), source).unwrap();
    let annotations = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests").join("proto");
    let mut compiler = Compiler::new([fixture.path(), annotations.as_path()]).unwrap();
    compiler.include_imports(true);
    compiler.include_source_info(true);
    compiler.open_file("test.proto").unwrap();
    compiler.encode_file_descriptor_set()
}

#[test]
#[cfg_attr(miri, ignore = "host filesystem tempdir and protox file I/O are unsupported under Miri")]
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
