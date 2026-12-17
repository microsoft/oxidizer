// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Disk-backed output checks for the build API.

#![allow(clippy::unwrap_used, reason = "test fixtures must fail immediately")]

use std::path::PathBuf;

use rest_over_grpc::build::{DescriptorOptions, Generator, OpenApiInfo, ServiceDefinition, compile_fds};

fn compile(source: &str) -> Vec<u8> {
    let fixture = tempfile::tempdir().unwrap();
    std::fs::write(fixture.path().join("test.proto"), source).unwrap();
    let annotations = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests").join("proto");
    let mut compiler = protox::Compiler::new([fixture.path(), annotations.as_path()]).unwrap();
    compiler.include_imports(true);
    compiler.include_source_info(true);
    compiler.open_file("test.proto").unwrap();
    compiler.encode_file_descriptor_set()
}

#[test]
#[cfg_attr(
    miri,
    ignore = "temporary directory and generated-file I/O are unavailable under Miri; native and cargo careful retain the write pipeline"
)]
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

    assert!(output.path().join("compilefds.rest.rs").exists());
    assert!(output.path().join("transcoder.rest.rs").exists());
}

#[test]
#[cfg_attr(
    miri,
    ignore = "temporary directory and generated-file I/O are unavailable under Miri; native and cargo careful retain OpenAPI merge writes"
)]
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

    let spec = std::fs::read_to_string(output.path().join("multi.openapi.json")).unwrap();
    assert!(spec.contains("/v1/alpha/{a}"), "alpha path merged: {spec}");
    assert!(spec.contains("/v1/beta/{b}"), "beta path merged: {spec}");
}
