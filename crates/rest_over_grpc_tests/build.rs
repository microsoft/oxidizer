// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![forbid(unsafe_code)]

//! Generates the static router and service fixtures used by benchmarks.
//!
//! The benchmark router comes from `bench_routes.rs`. The custom library service
//! fixture backs the generation benchmarks and the crate's OpenAPI coverage.

use std::path::PathBuf;
use std::{env, fs};

use http_path_template::{Grammar, PathTemplate};
use rest_over_grpc::build::{DescriptorOptions, Generator, HttpRule, OpenApiInfo, ServiceDefinition, generate_router};
use routerama::HttpMethod;

include!("bench_routes.rs");

fn main() {
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR is set for build scripts"));
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR is set for build scripts"));

    let mut rules = Vec::new();
    for (rpc, method, pattern) in ROUTES {
        let http = http_method(method).expect("known HTTP method in the benchmark route table");
        let template = PathTemplate::parse(pattern, Grammar::default()).expect("benchmark route templates parse cleanly");
        rules.push(HttpRule::new(*rpc, http, template));
    }
    let bench_router = generate_router(rules);
    fs::write(out_dir.join("bench_router.rs"), bench_router.to_string()).expect("writing the benchmark router succeeds");

    let proto_dir = manifest.join("proto");
    build_custom(&proto_dir, &out_dir.join("custom"));

    println!("cargo:rerun-if-changed=bench_routes.rs");
    println!("cargo:rerun-if-changed=proto/library.proto");
    println!("cargo:rerun-if-changed=proto/google/api/annotations.proto");
    println!("cargo:rerun-if-changed=proto/google/api/http.proto");
    println!("cargo:rerun-if-changed=build.rs");
}

/// The custom-handler modality: the library service.
///
/// `prost` generates only the message structs (no server); the generated REST
/// service trait is implemented directly, so the `tonic` bridge is disabled. An
/// OpenAPI 3.1 document is emitted alongside describing the transcoded surface.
fn build_custom(proto_dir: &std::path::Path, out_dir: &std::path::Path) {
    fs::create_dir_all(out_dir).expect("the custom output directory is created");

    let mut compiler = protox::Compiler::new([proto_dir]).expect("protox compiler initializes");
    compiler.include_imports(true);
    compiler.include_source_info(true);
    compiler.open_file("library.proto").expect("the example proto compiles");
    let descriptor_bytes = compiler.encode_file_descriptor_set();

    prost_build::Config::new()
        .out_dir(out_dir)
        .compile_fds(compiler.file_descriptor_set())
        .expect("prost generates the message structs");

    pbjson_build::Builder::new()
        .register_descriptors(&descriptor_bytes)
        .expect("pbjson registers the descriptors")
        .out_dir(out_dir)
        .build(&[".library"])
        .expect("pbjson generates the serde impls");

    Generator::builder()
        .emit_tonic_bridge(false)
        .emit_openapi_spec(Some(OpenApiInfo::new("Library", "v1")))
        .build()
        .add_all(
            ServiceDefinition::from_fds(&descriptor_bytes, &DescriptorOptions::new().package(".library"))
                .expect("the http annotations decode"),
        )
        .write(out_dir)
        .expect("the generated REST service code is written");
}

/// Maps an uppercase HTTP method name from a route table to an [`HttpMethod`],
/// returning `None` for an unrecognized method.
fn http_method(method: &str) -> Option<HttpMethod> {
    Some(match method {
        "GET" => HttpMethod::GET,
        "PUT" => HttpMethod::PUT,
        "POST" => HttpMethod::POST,
        "DELETE" => HttpMethod::DELETE,
        "PATCH" => HttpMethod::PATCH,
        _ => return None,
    })
}
