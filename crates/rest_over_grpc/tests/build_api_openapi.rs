// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Integration tests for OpenAPI generation through the public `rest_over_grpc::build` API.

#![cfg(not(miri))] // filesystem I/O is unsupported under Miri.
#![allow(
    clippy::unwrap_used,
    clippy::panic,
    reason = "scratch-directory fixture assertions run only in tests"
)]

use std::collections::BTreeMap;

use http_path_template::{Grammar, PathTemplate};
use protox::file::{File, FileResolver, GoogleFileResolver};
use protox::{Compiler, Error};
use rest_over_grpc::build::{DescriptorOptions, Generator, HttpRule, OpenApiInfo, ServiceDefinition};
use routerama::HttpMethod;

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

/// Compiles an inline proto with its imports entirely in memory.
fn descriptor_set(source: &str) -> Vec<u8> {
    let mut compiler = Compiler::with_file_resolver(InMemoryResolver::new(&[("api.proto", source)]));
    compiler.include_imports(true);
    compiler.include_source_info(true);
    compiler.open_file("api.proto").expect("proto compiles");
    compiler.encode_file_descriptor_set()
}

const PROTO: &str = r#"
    syntax = "proto3";
    package api;
    import "google/api/annotations.proto";
    message GetThingRequest { string id = 1; }
    message Thing { string id = 1; }
    service ThingService {
        rpc GetThing(GetThingRequest) returns (Thing) {
            option (google.api.http) = { get: "/v1/things/{id}" };
        }
    }
"#;

#[test]
fn write_emits_openapi_document_for_named_package() {
    let descriptor = descriptor_set(PROTO);
    let out = tempfile::tempdir().unwrap();
    assert!(!out.path().join("api.openapi.json").exists());

    Generator::builder()
        .emit_tonic_bridge(false)
        .emit_openapi_spec(Some(OpenApiInfo::new("Things API", "v1")))
        .build()
        .add_all(ServiceDefinition::from_fds(&descriptor, &DescriptorOptions::new().package(".api")).expect("decode"))
        .write(out.path())
        .expect("writes");

    assert!(out.path().join("api.rest.rs").exists(), "code still written");
    let spec = std::fs::read_to_string(out.path().join("api.openapi.json")).expect("spec file exists");
    assert!(spec.contains("\"openapi\": \"3.1.0\""), "{spec}");
    assert!(spec.contains("/v1/things/{id}"));
    assert!(spec.contains("Things API"));
}

#[test]
fn write_emits_openapi_document_for_default_package() {
    const NO_PACKAGE: &str = r#"
        syntax = "proto3";
        import "google/api/annotations.proto";
        message R { string id = 1; }
        service S {
            rpc G(R) returns (R) { option (google.api.http) = { get: "/x/{id}" }; }
        }
    "#;
    let descriptor = descriptor_set(NO_PACKAGE);
    let out = tempfile::tempdir().unwrap();
    assert!(!out.path().join("s.openapi.json").exists());

    Generator::builder()
        .emit_tonic_bridge(false)
        .emit_openapi_spec(Some(OpenApiInfo::new("Default", "v1")))
        .build()
        .add_all(ServiceDefinition::from_fds(&descriptor, &DescriptorOptions::new()).expect("decode"))
        .write(out.path())
        .expect("writes");

    assert!(out.path().join("s.openapi.json").exists(), "default-package spec written");
}

#[test]
fn write_merges_different_verbs_on_one_openapi_path_and_rejects_duplicate_verb() {
    const TWO_SERVICES: &str = r#"
        syntax = "proto3";
        package shared;
        import "google/api/annotations.proto";
        message R { string id = 1; }
        service A { rpc Get(R) returns (R) { option (google.api.http) = { get: "/v1/items/{id}" }; } }
        service B { rpc Delete(R) returns (R) { option (google.api.http) = { delete: "/v1/items/{id}" }; } }
        service C { rpc OtherGet(R) returns (R) { option (google.api.http) = { get: "/v1/items/{id}" }; } }
    "#;
    let descriptor = descriptor_set(TWO_SERVICES);
    let services = ServiceDefinition::from_fds(&descriptor, &DescriptorOptions::new()).unwrap();
    let out = tempfile::tempdir().unwrap();
    assert!(!out.path().join("shared.openapi.json").exists());
    let mut generator = Generator::builder()
        .emit_tonic_bridge(false)
        .emit_openapi_spec(Some(OpenApiInfo::new("Shared", "v1")))
        .build();
    generator.add_all(services[..2].to_vec());
    generator.write(out.path()).unwrap();
    let spec: serde_json::Value = serde_json::from_slice(&std::fs::read(out.path().join("shared.openapi.json")).unwrap()).unwrap();
    assert_eq!(spec["paths"]["/v1/items/{id}"]["get"]["operationId"], "Get");
    assert_eq!(spec["paths"]["/v1/items/{id}"]["delete"]["operationId"], "Delete");
    generator.add(services[2].clone());
    let error = generator.write(out.path()).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
    assert!(error.to_string().contains("get /v1/items/{id}"));
}

#[test]
fn generate_reports_conflicting_operations_in_one_service() {
    let descriptor = descriptor_set(
        r#"
        syntax = "proto3";
        package conflicts;
        import "google/api/annotations.proto";
        message R { string id = 1; }
        service S {
            rpc First(R) returns (R) { option (google.api.http) = { get: "/v1/items/{id}" }; }
            rpc Second(R) returns (R) { option (google.api.http) = { get: "/v1/items/{id}" }; }
        }
        "#,
    );
    let mut generator = Generator::builder()
        .emit_openapi_spec(Some(OpenApiInfo::new("Conflicts", "v1")))
        .build();
    generator.add_all(ServiceDefinition::from_fds(descriptor, &DescriptorOptions::new()).unwrap());
    let error = generator.generate().err().unwrap();
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
    assert!(error.to_string().contains("get /v1/items/{id}"));
}

#[test]
fn generate_exposes_the_openapi_spec_per_service() {
    let descriptor = descriptor_set(PROTO);

    let mut with_spec = Generator::builder()
        .emit_openapi_spec(Some(OpenApiInfo::new("Things API", "v1")))
        .build();
    with_spec.add_all(ServiceDefinition::from_fds(&descriptor, &DescriptorOptions::new().package(".api")).expect("decode"));
    let generated = with_spec.generate().unwrap().1;
    let spec = generated[0]
        .openapi_spec()
        .expect("descriptor-decoded service carries an OpenAPI spec");
    assert!(spec.contains("\"openapi\": \"3.1.0\""), "{spec}");
    assert!(spec.contains("/v1/things/{id}"));
    assert!(spec.contains("Things API"));

    let mut no_spec = Generator::new();
    no_spec.add_all(ServiceDefinition::from_fds(&descriptor, &DescriptorOptions::new().package(".api")).expect("decode"));
    assert!(no_spec.generate().unwrap().1[0].openapi_spec().is_none());

    let mut manual = Generator::builder()
        .emit_openapi_spec(Some(OpenApiInfo::new("Manual", "v1")))
        .build();
    let mut service = ServiceDefinition::new("Manual", None);
    service.add_method(
        HttpRule::new(
            "Get",
            HttpMethod::GET,
            PathTemplate::parse("/v1/x/{id}", Grammar::default()).expect("valid path template"),
        ),
        "crate::Req",
        "crate::Resp",
        None,
    );
    manual.add(service);
    assert!(manual.generate().unwrap().1[0].openapi_spec().is_none());
}
