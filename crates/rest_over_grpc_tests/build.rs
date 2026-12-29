// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![forbid(unsafe_code)]

//! Generates the static routers exercised by this crate's benchmark and tests.
//!
//! Both are produced from route tables with `routerama_build`, targeting the
//! runtime helpers re-exported by `rest_over_grpc` (no `.proto`, no `prost`):
//! a large GitHub-like table (`bench_routes.rs`) for the
//! `grs_router_vs_matchit` benchmark and its smoke test, and a small table of
//! tricky routing cases for the correctness tests.

use std::fmt::Write as _;
use std::path::PathBuf;
use std::{env, fs, io};

use http_path_template::{Grammar, PathTemplate};
use quote::quote;
use rest_over_grpc::build::{DescriptorOptions, Generator, OpenApiInfo, ServiceDefinition, compile_fds};
use routerama::HttpMethod;

include!("bench_routes.rs");

fn main() -> io::Result<()> {
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR is set for build scripts"));
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR is set for build scripts"));

    let bench_router = generate_router(ROUTES);
    fs::write(out_dir.join("bench_router.rs"), bench_router).expect("writing the benchmark router succeeds");

    let coverage_table: &[(&str, &str, &str)] = &[
        ("SystemConfig", "GET", "/v1/system/config"),
        ("TenantSettings", "GET", "/v1/{tenant}/settings"),
        ("GetBook", "GET", "/v1/books/{book}"),
        ("ArchiveBook", "POST", "/v1/books/{book}:archive"),
        ("GetItem", "GET", "/v1/items/{item.id}"),
        ("GetTree", "GET", "/v1/tree/{path=**}"),
        ("GetFixedPrefix", "GET", "/v1/lookup/{name=items/*}"),
        ("SearchShelf", "GET", "/v1/search/{name=shelves/*}"),
        ("GetX", "GET", "/v1/x"),
        ("GetXY", "GET", "/v1/x/y"),
    ];
    let coverage_router = generate_router(coverage_table);
    fs::write(out_dir.join("coverage_router.rs"), coverage_router).expect("writing the coverage router succeeds");

    // Each pipeline emits `transcoder.rest.rs`, so their output directories must differ.
    let proto_dir = manifest.join("proto");
    build_tonic_bridge(&proto_dir, &out_dir.join("tonic_bridge"));
    build_bridge_path_fixture(&proto_dir, &out_dir.join("bridge_path_fixture"));
    build_custom(
        &proto_dir,
        &out_dir.join("custom"),
        "library.proto",
        Some(OpenApiInfo::new("Library", "v1")),
    );
    build_width_fixture(&proto_dir, &out_dir.join("width"))?;

    println!("cargo:rerun-if-changed=bench_routes.rs");
    println!("cargo:rerun-if-changed=proto/greeter.proto");
    println!("cargo:rerun-if-changed=proto/bridge_paths.proto");
    println!("cargo:rerun-if-changed=proto/other.proto");
    println!("cargo:rerun-if-changed=proto/library.proto");
    println!("cargo:rerun-if-changed=proto/google/api/annotations.proto");
    println!("cargo:rerun-if-changed=proto/google/api/http.proto");
    println!("cargo:rerun-if-changed=build.rs");
    Ok(())
}

/// Generates a standalone router from validated route-table entries.
fn generate_router(routes: &[(&str, &str, &str)]) -> String {
    // Benchmark and integration-test targets import the generated `Route` enum.
    let public = true;
    let mut generator = routerama_build::Generator::new("Route", public);
    generator.runtime_path(quote! { ::rest_over_grpc::codegen_helpers });

    for &(rpc, method, pattern) in routes {
        let http = http_method(method).expect("route tables contain only known HTTP methods");
        let template = PathTemplate::parse(pattern, Grammar::default()).expect("route-table path templates parse cleanly");
        generator.add(routerama_build::Route::new(rpc.to_owned(), http.as_str(), template));
    }

    generator.generate().to_string()
}

/// Compiles a generated bridge whose acronym-bearing service uses both a
/// same-name package message and a cross-package message.
fn build_bridge_path_fixture(proto_dir: &std::path::Path, out_dir: &std::path::Path) {
    fs::create_dir_all(out_dir).expect("the bridge path fixture output directory is created");

    let mut compiler = protox::Compiler::new([proto_dir]).expect("protox compiler initializes");
    compiler.include_imports(true);
    compiler.open_file("bridge_paths.proto").expect("the bridge path fixture compiles");
    let descriptor_bytes = compiler.encode_file_descriptor_set();

    tonic_prost_build::configure()
        .build_client(false)
        .build_server(true)
        .build_transport(false)
        .out_dir(out_dir)
        .compile_fds(compiler.file_descriptor_set())
        .expect("tonic generates the bridge path fixture");

    pbjson_build::Builder::new()
        .register_descriptors(&descriptor_bytes)
        .expect("pbjson registers the bridge path fixture descriptors")
        .out_dir(out_dir)
        .build(&[".bridge_paths", ".other"])
        .expect("pbjson generates the bridge path fixture serde impls");

    compile_fds(&descriptor_bytes, out_dir).expect("the bridge path fixture REST code is written");
}

/// The tonic-bridge modality: the greeter service.
///
/// `tonic` generates the messages and the `greeter_server::Greeter` server
/// trait; `rest_over_grpc::build` then emits the REST trait + transcoder and the
/// guarded `tonic` bridge (on by default).
fn build_tonic_bridge(proto_dir: &std::path::Path, out_dir: &std::path::Path) {
    fs::create_dir_all(out_dir).expect("the tonic_bridge output directory is created");

    let mut compiler = protox::Compiler::new([proto_dir]).expect("protox compiler initializes");
    compiler.include_imports(true);
    compiler.open_file("greeter.proto").expect("the greeter proto compiles");
    let descriptor_bytes = compiler.encode_file_descriptor_set();

    tonic_prost_build::configure()
        .build_client(false)
        .build_server(true)
        .build_transport(false)
        .out_dir(out_dir)
        .compile_fds(compiler.file_descriptor_set())
        .expect("tonic generates the messages and server trait");

    pbjson_build::Builder::new()
        .register_descriptors(&descriptor_bytes)
        .expect("pbjson registers the descriptors")
        .out_dir(out_dir)
        .build(&[".greeter"])
        .expect("pbjson generates the serde impls");

    compile_fds(&descriptor_bytes, out_dir).expect("the http annotations decode and the generated REST service code is written");
}

/// Exercise generated alias lookups up to the query pair limit without
/// changing the message sizes in the library benchmarks.
fn build_width_fixture(proto_dir: &std::path::Path, out_dir: &std::path::Path) -> io::Result<()> {
    fs::create_dir_all(out_dir).inspect_err(|_| eprintln!("Failed to create width fixture directory {}", out_dir.display()))?;
    let mut proto = String::from(
        r#"syntax = "proto3";
        package library;
        import "google/api/annotations.proto";
        service Echo {
            rpc Read(Input) returns (Input) { option (google.api.http) = { get: "/read" }; }
        }
        message Input { Options options = 1; }
        message Options {
        "#,
    );
    for i in 0..128 {
        writeln!(proto, "uint32 field_{i} = {} [json_name = \"k{i}\"];", i + 1).expect("writing to a String cannot fail");
    }
    proto.push('}');
    let schema = out_dir.join("width.proto");
    fs::write(&schema, proto).inspect_err(|_| eprintln!("Failed to write width fixture schema {}", schema.display()))?;
    build_custom(proto_dir, out_dir, "width.proto", None);
    Ok(())
}

/// The custom-handler modality: the library service and width benchmark.
///
/// `prost` generates only the message structs (no server); the generated REST
/// service trait is implemented directly, so the `tonic` bridge is disabled.
fn build_custom(proto_dir: &std::path::Path, out_dir: &std::path::Path, file: &str, openapi: Option<OpenApiInfo>) {
    fs::create_dir_all(out_dir).expect("the custom output directory is created");

    let mut compiler = protox::Compiler::new([proto_dir, out_dir]).expect("protox compiler initializes");
    compiler.include_imports(true);
    compiler.include_source_info(true);
    compiler.open_file(file).expect("the custom service proto compiles");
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
        .emit_openapi_spec(openapi)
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
