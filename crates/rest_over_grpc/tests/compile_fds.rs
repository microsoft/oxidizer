// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Disk-backed `compile_fds` output checks.

#![allow(clippy::unwrap_used, reason = "test fixtures must fail immediately")]

use std::fs::{read_to_string, write};
use std::path::PathBuf;

use protox::Compiler;
use rest_over_grpc::build::compile_fds;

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
