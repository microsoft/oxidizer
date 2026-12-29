// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! `compile_fds` output checks with in-memory protobuf fixtures.

#![allow(clippy::unwrap_used, reason = "test fixtures must fail immediately")]

use std::fs::read_to_string;

use rest_over_grpc::build::compile_fds;

fn compile(source: &str) -> Vec<u8> {
    rest_over_grpc_fixtures::compile_files(&[("test.proto", source)], true)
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
