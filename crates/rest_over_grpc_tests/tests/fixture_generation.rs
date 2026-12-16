// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Verifies that every checked-in generated fixture matches its generator.

#[cfg(not(miri))]
use std::{
    fs,
    path::{Path, PathBuf},
};

use http_path_template::{Grammar, PathTemplate};
use rest_over_grpc::build::{HttpRule, compile_fds, generate_router};
use routerama::HttpMethod;
#[cfg(not(miri))]
use tempfile::TempDir;

#[test]
fn coverage_router_matches_generator() {
    let routes: &[(&str, &str, &str)] = &[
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
    let rules = routes.iter().map(|(rpc, method, pattern)| {
        let method = http_method(method).expect("known HTTP method in the coverage route table");
        let template = PathTemplate::parse(pattern, Grammar::default()).expect("coverage route template parses");
        HttpRule::new(*rpc, method, template)
    });

    assert_eq!(
        generate_router(rules).to_string(),
        include_str!("../src/fixtures/coverage_router.rs")
    );
}

#[cfg(not(miri))]
#[test]
fn tonic_bridge_fixtures_match_generators() {
    let output = TempDir::new().expect("temporary output directory is created");
    generate_tonic_bridge(proto_dir(), output.path());

    assert_fixtures(
        output.path(),
        &[
            ("google.api.rs", include_str!("../src/fixtures/tonic_bridge/google.api.rs")),
            ("greeter.rs", include_str!("../src/fixtures/tonic_bridge/greeter.rs")),
            ("greeter.serde.rs", include_str!("../src/fixtures/tonic_bridge/greeter.serde.rs")),
            ("greeter.rest.rs", include_str!("../src/fixtures/tonic_bridge/greeter.rest.rs")),
            (
                "transcoder.rest.rs",
                include_str!("../src/fixtures/tonic_bridge/transcoder.rest.rs"),
            ),
        ],
    );
}

#[cfg(not(miri))]
#[test]
fn bridge_path_fixtures_match_generators() {
    let output = TempDir::new().expect("temporary output directory is created");
    generate_bridge_path_fixture(proto_dir(), output.path());

    assert_fixtures(
        output.path(),
        &[
            ("google.api.rs", include_str!("../src/fixtures/bridge_path_fixture/google.api.rs")),
            (
                "bridge_paths.rs",
                include_str!("../src/fixtures/bridge_path_fixture/bridge_paths.rs"),
            ),
            (
                "bridge_paths.serde.rs",
                include_str!("../src/fixtures/bridge_path_fixture/bridge_paths.serde.rs"),
            ),
            (
                "bridge_paths.rest.rs",
                include_str!("../src/fixtures/bridge_path_fixture/bridge_paths.rest.rs"),
            ),
            ("other.rs", include_str!("../src/fixtures/bridge_path_fixture/other.rs")),
            ("other.serde.rs", include_str!("../src/fixtures/bridge_path_fixture/other.serde.rs")),
            (
                "transcoder.rest.rs",
                include_str!("../src/fixtures/bridge_path_fixture/transcoder.rest.rs"),
            ),
        ],
    );
}

/// Maps a route-table method name to the generator's HTTP method type.
fn http_method(method: &str) -> Option<HttpMethod> {
    Some(match method {
        "GET" => HttpMethod::GET,
        "POST" => HttpMethod::POST,
        _ => return None,
    })
}

/// Locates the protobuf inputs used by both generated fixture pipelines.
#[cfg(not(miri))]
fn proto_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("proto")
}

/// Regenerates the tonic bridge fixture in an isolated output directory.
#[cfg(not(miri))]
fn generate_tonic_bridge(proto_dir: PathBuf, output: &Path) {
    let mut compiler = protox::Compiler::new([proto_dir]).expect("protox compiler initializes");
    compiler.include_imports(true);
    compiler.open_file("greeter.proto").expect("the greeter proto compiles");
    let descriptor_bytes = compiler.encode_file_descriptor_set();

    tonic_prost_build::configure()
        .build_client(false)
        .build_server(true)
        .build_transport(false)
        .out_dir(output)
        .compile_fds(compiler.file_descriptor_set())
        .expect("tonic generates the greeter fixture");

    pbjson_build::Builder::new()
        .register_descriptors(&descriptor_bytes)
        .expect("pbjson registers the greeter descriptors")
        .out_dir(output)
        .build(&[".greeter"])
        .expect("pbjson generates the greeter serde fixture");

    compile_fds(&descriptor_bytes, output).expect("REST generation writes the greeter fixture");
}

/// Regenerates the bridge path regression fixture in an isolated directory.
#[cfg(not(miri))]
fn generate_bridge_path_fixture(proto_dir: PathBuf, output: &Path) {
    let mut compiler = protox::Compiler::new([proto_dir]).expect("protox compiler initializes");
    compiler.include_imports(true);
    compiler.open_file("bridge_paths.proto").expect("the bridge path fixture compiles");
    let descriptor_bytes = compiler.encode_file_descriptor_set();

    tonic_prost_build::configure()
        .build_client(false)
        .build_server(true)
        .build_transport(false)
        .out_dir(output)
        .compile_fds(compiler.file_descriptor_set())
        .expect("tonic generates the bridge path fixture");

    pbjson_build::Builder::new()
        .register_descriptors(&descriptor_bytes)
        .expect("pbjson registers the bridge path descriptors")
        .out_dir(output)
        .build(&[".bridge_paths", ".other"])
        .expect("pbjson generates the bridge path serde fixture");

    compile_fds(&descriptor_bytes, output).expect("REST generation writes the bridge path fixture");
}

/// Compares each checked-in fixture to the corresponding generated file.
#[cfg(not(miri))]
fn assert_fixtures(output: &Path, fixtures: &[(&str, &str)]) {
    for (file, expected) in fixtures {
        let actual = fs::read_to_string(output.join(file)).expect("generated fixture is readable UTF-8");
        assert_eq!(actual, *expected, "fixture drift in {file}");
    }
}
