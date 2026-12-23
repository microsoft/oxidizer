// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Integration tests for the public `rest_over_grpc::build` API: assembling
//! service definitions, generating/writing code, the descriptor pipeline, and
//! the smaller building blocks.

#![cfg(all(feature = "build", not(miri)))] // filesystem I/O is unsupported under Miri.
#![allow(
    clippy::unwrap_used,
    clippy::panic,
    reason = "scratch-directory fixture assertions run only in tests"
)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use http_path_template::{Grammar, PathTemplate};
#[cfg(feature = "private-test-util")]
use rest_over_grpc::build::generate_router;
use rest_over_grpc::build::{Binding, Generator, HttpRule, ResponseBody, ServiceDefinition};
use routerama::HttpMethod;

static NEXT_DIR: AtomicUsize = AtomicUsize::new(0);

struct ScratchDir(PathBuf);

impl ScratchDir {
    fn new(label: &str) -> Self {
        let target = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target");
        std::fs::create_dir_all(&target).unwrap();
        loop {
            let unique = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
            let timestamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
            let path = target.join(format!("rog_build_api_{label}_{}_{timestamp}_{unique}", std::process::id()));
            match std::fs::create_dir(&path) {
                Ok(()) => {
                    assert!(std::fs::read_dir(&path).unwrap().next().is_none(), "new scratch directory is empty");
                    return Self(path);
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => panic!("cannot create scratch directory: {error}"),
            }
        }
    }
}

impl AsRef<Path> for ScratchDir {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

impl std::ops::Deref for ScratchDir {
    type Target = PathBuf;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn supplied_annotation_sources_override_vendored_defaults() {
    let files = [
        ("google/api/http.proto", r#"syntax = "proto3"; message CustomRule {}"#),
        ("google/api/annotations.proto", r#"syntax = "proto3"; message CustomAnnotation {}"#),
    ];
    let descriptor = rest_over_grpc_fixtures::compile_files(&files, true);
    let pool = prost_reflect::DescriptorPool::decode(descriptor.as_slice()).unwrap();
    assert!(pool.get_message_by_name("CustomRule").is_some());
    assert!(pool.get_message_by_name("CustomAnnotation").is_some());
}

#[test]
fn generated_trait_names_must_be_unique_within_each_module() {
    let services = |module: &str| {
        let mut first = ServiceDefinition::new("Self", None);
        first.set_module_name("library");
        let mut second = ServiceDefinition::new("Self_", None);
        second.set_module_name(module);
        [first, second]
    };
    let mut generator = Generator::builder().emit_tonic_bridge(false).build();
    generator.add_all(services("library"));
    let error = generator.generate().unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
    assert_eq!(
        error.to_string(),
        "services `Self` in `library` and `Self_` in `library` both generate trait `Self_` in the same Rust module"
    );
    Generator::new().add_all(services("catalog")).generate().unwrap();
}

#[test]
fn trait_collisions_use_the_dispatchers_rust_module_path() {
    let mut first = ServiceDefinition::new("Library", None);
    first.set_module_name("DemoApi.BookStore");
    let mut second = ServiceDefinition::new("Library", None);
    second.set_module_name("demo_api.book_store");
    let error = Generator::new().add_all([first, second]).generate().unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
    assert_eq!(
        error.to_string(),
        "services `Library` in `DemoApi.BookStore` and `Library` in `demo_api.book_store` both generate trait `Library` in the same Rust module"
    );
}

#[test]
fn dispatcher_request_paths_cannot_be_shadowed_by_handler_generics() {
    for (module, request, expected) in [
        ("", "self::T0", "self::T0"),
        ("catalog", "super::T0", "self::T0"),
        ("catalog.books", "super::super::T0", "self::T0"),
        ("catalog", "super::super::super::T0", "super::super::T0"),
    ] {
        let mut service = ServiceDefinition::new("Library", None);
        service
            .set_module_name(module)
            .add_method(rule("Read", HttpMethod::GET, "/read"), request, "Reply", None);
        let (dispatcher, _) = Generator::new().add(service).generate().unwrap();
        let compact: String = dispatcher.to_string().split_whitespace().collect();
        syn::parse2::<syn::File>(dispatcher).unwrap();
        let decoder_type = compact.split_once("decode_request::<").unwrap().1.split_once('>').unwrap().0;
        assert_eq!(decoder_type, expected, "{module} {request}");
    }
}

#[test]
fn manual_dispatch_preserves_relative_paths_and_distinct_handler_names() {
    use syn::visit::Visit;

    struct DispatchArms(Vec<String>);

    impl<'ast> Visit<'ast> for DispatchArms {
        fn visit_arm(&mut self, i: &'ast syn::Arm) {
            let body = &i.body;
            let compact: String = quote::quote!(#body).to_string().split_whitespace().collect();
            if compact.contains(".keyword_service(") {
                self.0.push(compact);
            }
        }
    }

    let services = [("a", "Library"), ("b", "Library"), ("c", "Library_0"), ("t", "T"), ("g", "G")];
    let mut generator = Generator::new();
    for (module, name) in services {
        let mapping = rule("KeywordService", HttpMethod::GET, &format!("/{module}/{{state}}")).path_field_enum("state", "super :: State");
        let mut service = ServiceDefinition::new(name, None);
        service
            .set_module_name(module)
            .add_method(mapping, "self :: Input", "self :: Output", None);
        generator.add(service);
    }
    let (dispatcher, outputs) = generator.generate().unwrap();
    let file = syn::parse2::<syn::File>(dispatcher).unwrap();
    let fields = file
        .items
        .iter()
        .find_map(|item| match item {
            syn::Item::Struct(item) if item.ident == "Transcoder" => Some(&item.fields),
            _ => None,
        })
        .unwrap();
    let fields: Vec<_> = fields.iter().map(|field| field.ident.as_ref().unwrap()).collect();
    assert_eq!(fields.len(), services.len());
    for (index, field) in fields.iter().enumerate() {
        assert!(!fields[..index].contains(field), "duplicate handler {field}");
    }
    let mut arms = DispatchArms(Vec::new());
    arms.visit_file(&file);
    assert_eq!(arms.0.len(), services.len());
    let dispatcher = prettyplease::unparse(&file);
    assert_eq!(outputs.len(), services.len());
    let compact: String = dispatcher.split_whitespace().collect();
    let enum_paths: Vec<_> = compact
        .split("::parse_path_enum_value(")
        .skip(1)
        .map(|call| call.split_once(',').unwrap().1.split_once(')').unwrap().0.trim_end_matches(','))
        .collect();
    assert_eq!(enum_paths, vec!["super::State::from_str_name"; services.len()]);
    for (((module, name), output), field) in services.into_iter().zip(outputs).zip(fields) {
        let request = format!("{module}::Input");
        let arm = arms.0.iter().find(|arm| arm.contains(&request)).unwrap();
        assert!(arm.contains(&format!("self.{field}.keyword_service(")), "{request}: {arm}");
        let bridge = prettyplease::unparse(&syn::parse2(output.tonic_bridge().unwrap().clone()).unwrap());
        let signature: String = bridge.split_whitespace().collect();
        let signature = signature
            .split_once("asyncfnkeyword_service(")
            .unwrap()
            .1
            .split_once('{')
            .unwrap()
            .0;
        assert!(signature.starts_with("&self,request:super::Input,"), "{signature}");
        assert!(signature.contains("->::core::result::Result<super::Output,"), "{signature}");
        assert!(bridge.contains(&format!("super::{name} for {name}RestBridge")), "{name}");
    }
}

fn rule(rpc: &str, method: HttpMethod, pattern: &str) -> HttpRule {
    HttpRule::new(
        rpc,
        method,
        PathTemplate::parse(pattern, Grammar::default()).expect("valid path template"),
    )
}

#[test]
fn generator_renders_and_inspects_services() {
    let mut library = ServiceDefinition::new("Library", None);
    library.add_method(
        rule("GetShelf", HttpMethod::GET, "/v1/shelves/{shelf}"),
        "crate::pb::GetShelfRequest",
        "crate::pb::Shelf",
        Some("Fetch a shelf by ID.".into()),
    );

    let mut generator = Generator::new();
    generator.add(library).add_all([ServiceDefinition::new("Empty", None)]);

    let (transcoder, generated) = generator.generate().unwrap();
    assert_eq!(generated.len(), 2);
    assert!(transcoder.to_string().contains("struct Transcoder"));
    let library = generated.iter().find(|g| g.trait_name() == "Library").expect("Library generated");
    assert_eq!(library.module_name(), "library");
    assert!(library.service_trait().to_string().contains(r#"doc = "Fetch a shelf by ID.""#));
    assert!(library.service_trait().to_string().contains("get_shelf"));
    assert!(library.tonic_bridge().is_some());
    assert!(library.service_trait().to_string().contains("pub trait Library"));
}

#[test]
fn generator_rejects_invalid_service_identifiers_and_escapes_keywords() {
    for name in ["", "Bad-Name", "Name ", "r#type", "__"] {
        let error = Generator::new().add(ServiceDefinition::new(name, None)).generate().unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
        assert!(error.to_string().contains(&format!("service name `{name}`")), "{error}");
    }
    let (transcoder, output) = Generator::new().add(ServiceDefinition::new("type", None)).generate().unwrap();
    assert!(output[0].service_trait().to_string().contains("trait r#type"));
    assert!(transcoder.to_string().contains("r#type :: r#type"));
}

#[test]
fn generator_writes_one_file_per_module() {
    let dir = ScratchDir::new("write");
    assert!(!dir.join("library.rest.rs").exists());

    let mut library = ServiceDefinition::new("Library", None);
    library.add_method(
        rule("GetShelf", HttpMethod::GET, "/v1/shelves/{shelf}"),
        "crate::pb::GetShelfRequest",
        "crate::pb::Shelf",
        None,
    );
    Generator::new().add(library).write(&dir).expect("writes generated code");

    let written = std::fs::read_to_string(dir.join("library.rest.rs")).expect("output file exists");
    assert!(written.contains("trait Library"));
}

#[test]
fn generator_concatenates_services_sharing_a_module() {
    let dir = ScratchDir::new("shared");
    assert!(!dir.join("catalog.rest.rs").exists());

    let mut books = ServiceDefinition::new("Books", None);
    books.set_module_name("catalog").add_method(
        rule("GetBook", HttpMethod::GET, "/v1/books/{book}"),
        "crate::Req",
        "crate::Resp",
        None,
    );
    let mut shelves = ServiceDefinition::new("Shelves", None);
    shelves.set_module_name("catalog").add_method(
        rule("GetShelf", HttpMethod::GET, "/v1/shelves/{shelf}"),
        "crate::Req",
        "crate::Resp",
        None,
    );

    Generator::new().add(books).add(shelves).write(&dir).expect("writes generated code");

    let written = std::fs::read_to_string(dir.join("catalog.rest.rs")).expect("shared module file exists");
    assert!(written.contains("trait Books"));
    assert!(written.contains("trait Shelves"));
}

#[test]
fn service_definition_name_and_module_default_from_trait() {
    let definition = ServiceDefinition::new("BookService", None);
    assert_eq!(definition.trait_name(), "BookService");
    assert_eq!(definition.module_name(), "book_service");
}

#[test]
fn binding_exposes_method_and_template() {
    let binding = Binding::new(
        HttpMethod::POST,
        PathTemplate::parse("/v1/shelves/{shelf}:archive", Grammar::default()).expect("valid"),
    )
    .response_body(ResponseBody::Field("shelf".to_owned()));
    assert_eq!(binding.method(), &HttpMethod::POST);
    assert_eq!(binding.template().verb(), Some("archive"));
}

#[cfg(feature = "private-test-util")]
#[test]
fn generate_router_is_standalone_and_covers_additional_bindings() {
    let rule = rule("GetShelf", HttpMethod::GET, "/v1/shelves/{shelf}").add_binding(Binding::new(
        HttpMethod::GET,
        PathTemplate::parse("/v1/libraries/{shelf}", Grammar::default()).expect("valid"),
    ));
    let code = generate_router([rule]).to_string();
    assert!(code.contains("GetShelf"));
    assert!(code.contains("libraries"));
}

#[cfg(feature = "build")]
mod descriptor {
    #[cfg(feature = "build-openapi")]
    use http_path_template::{Grammar, PathTemplate};
    #[cfg(feature = "build-openapi")]
    use rest_over_grpc::build::Generator;
    use rest_over_grpc::build::{DescriptorOptions, ServiceDefinition, compile_fds};

    /// Compiles an inline proto (with the vendored `google.api` annotations) into
    /// an encoded `FileDescriptorSet`, mirroring what a `build.rs` produces.
    fn descriptor_set(source: &str) -> Vec<u8> {
        rest_over_grpc_fixtures::compile_files(&[("api.proto", source)], true)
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
    fn from_fds_decodes_annotated_services() {
        let descriptor = descriptor_set(PROTO);
        let options = DescriptorOptions::new()
            .package(".api")
            .extern_path(".google.protobuf.Empty", "::prost_types::Empty");
        let services = ServiceDefinition::from_fds(&descriptor, &options).expect("services decode");
        assert_eq!(services.len(), 1);
        assert_eq!(services[0].trait_name(), "ThingService");
    }

    #[test]
    fn dotted_json_names_are_rejected_in_query_reachable_messages() {
        let decode = |extra_field: &str| {
            let descriptor = descriptor_set(&format!(
                r#"
                syntax = "proto3";
                import "google/api/annotations.proto";
                message Metadata {{ string name = 1 [json_name = "metadata.name"]; }}
                message Item {{ Metadata details = 1; Item next = 2; }}
                message Request {{ repeated Item items = 1; {extra_field} }}
                service Items {{ rpc Put(Request) returns (Request) {{ option (google.api.http) = {{ put: "/items" body: "*" }}; }} }}
                "#
            ));
            ServiceDefinition::from_fds(descriptor, &DescriptorOptions::new())
        };

        decode("").unwrap();
        let error = decode("Item primary = 2;").unwrap_err();
        assert!(!error.is_malformed(), "{error}");
        assert!(error.to_string().contains("metadata.name"), "{error}");
    }

    #[test]
    fn revisiting_a_message_does_not_skip_other_list_elements() {
        let descriptor = descriptor_set(
            r#"
            syntax = "proto3";
            import "google/api/annotations.proto";
            message Item { string book_id = 1; string other = 2 [json_name = "book_id"]; }
            // Revisit Request before Item so stopping at the recursive edge would miss the conflict.
            message Request { repeated Request children = 1; repeated Item items = 2; }
            service Items { rpc Put(Request) returns (Request) { option (google.api.http) = { put: "/items" body: "*" }; } }
            "#,
        );
        let error = ServiceDefinition::from_fds(descriptor, &DescriptorOptions::new()).unwrap_err();
        assert!(!error.is_malformed(), "{error}");
        assert!(error.to_string().contains("book_id"), "{error}");
    }

    #[test]
    fn compile_fds_writes_generated_code() {
        let descriptor = descriptor_set(PROTO);
        let out = super::ScratchDir::new("compile_fds");
        assert!(!out.join("api.rest.rs").exists());

        compile_fds(&descriptor, &out).unwrap();
        let parse = |name: &str| syn::parse_file(&std::fs::read_to_string(out.join(name)).unwrap()).unwrap();
        assert!(
            parse("api.rest.rs")
                .items
                .iter()
                .any(|item| matches!(item, syn::Item::Trait(t) if t.ident == "ThingService"))
        );
        assert!(
            parse("transcoder.rest.rs")
                .items
                .iter()
                .any(|item| matches!(item, syn::Item::Struct(s) if s.ident == "Transcoder"))
        );
    }

    #[test]
    fn decode_error_retains_the_descriptor_pool_cause() {
        let error = ServiceDefinition::from_fds([0xff], &DescriptorOptions::new()).unwrap_err();
        assert!(error.is_decode());
        let source = std::error::Error::source(&error).unwrap();
        assert!(source.is::<prost_reflect::DescriptorError>());
        assert_eq!(error.to_string(), format!("failed to decode the descriptor set: {source}"));
    }

    #[test]
    fn compile_fds_rejects_a_package_named_like_the_dispatcher_before_writing() {
        let descriptor = descriptor_set(&PROTO.replace("package api;", "package Transcoder;"));
        let dir = tempfile::tempdir().unwrap();
        let error = compile_fds(&descriptor, &dir).unwrap_err();
        assert!(!error.is_io(), "{error}");
        assert!(error.to_string().contains("module `Transcoder`"), "{error}");
        assert!(error.to_string().contains("transcoder.rest.rs"), "{error}");
        assert!(std::fs::read_dir(&dir).unwrap().next().is_none());
    }

    #[test]
    fn compile_fds_reports_a_write_error() {
        let descriptor = descriptor_set(PROTO);
        let dir = super::ScratchDir::new("write_error");
        let bad = dir.join("missing").join("nested");
        assert!(!bad.exists());
        let error = compile_fds(&descriptor, &bad).expect_err("write fails");
        assert!(error.is_io(), "{error}");
        assert!(error.to_string().contains("failed to write"));
        assert!(std::error::Error::source(&error).is_some());
    }

    #[cfg(feature = "build-openapi")]
    #[test]
    fn write_emits_openapi_document_for_named_package() {
        use rest_over_grpc::build::OpenApiInfo;

        let descriptor = descriptor_set(PROTO);
        let out = super::ScratchDir::new("openapi_named");
        assert!(!out.join("api.openapi.json").exists());

        Generator::builder()
            .emit_tonic_bridge(false)
            .emit_openapi_spec(Some(OpenApiInfo::new("Things API", "v1")))
            .build()
            .add_all(ServiceDefinition::from_fds(&descriptor, &DescriptorOptions::new().package(".api")).expect("decode"))
            .write(&out)
            .expect("writes");

        assert!(out.join("api.rest.rs").exists(), "code still written");
        let spec = std::fs::read_to_string(out.join("api.openapi.json")).expect("spec file exists");
        assert!(spec.contains("\"openapi\": \"3.1.0\""), "{spec}");
        assert!(spec.contains("/v1/things/{id}"));
        assert!(spec.contains("Things API"));
    }

    #[cfg(feature = "build-openapi")]
    #[test]
    fn write_emits_openapi_document_for_default_package() {
        use rest_over_grpc::build::OpenApiInfo;

        const NO_PACKAGE: &str = r#"
            syntax = "proto3";
            import "google/api/annotations.proto";
            message R { string id = 1; }
            service S {
                rpc G(R) returns (R) { option (google.api.http) = { get: "/x/{id}" }; }
            }
        "#;
        let descriptor = descriptor_set(NO_PACKAGE);
        let out = super::ScratchDir::new("openapi_default");
        assert!(!out.join("s.openapi.json").exists());

        Generator::builder()
            .emit_tonic_bridge(false)
            .emit_openapi_spec(Some(OpenApiInfo::new("Default", "v1")))
            .build()
            .add_all(ServiceDefinition::from_fds(&descriptor, &DescriptorOptions::new()).expect("decode"))
            .write(&out)
            .expect("writes");

        assert!(out.join("s.openapi.json").exists(), "default-package spec written");
    }

    #[cfg(feature = "build-openapi")]
    #[test]
    fn write_merges_openapi_documents_for_services_sharing_a_package() {
        use rest_over_grpc::build::OpenApiInfo;

        const TWO_SERVICES: &str = r#"
            syntax = "proto3";
            package shared;
            import "google/api/annotations.proto";
            message R { string id = 1; }
            service A { rpc GetA(R) returns (R) { option (google.api.http) = { get: "/v1/a/{id}" }; } }
            service B { rpc GetB(R) returns (R) { option (google.api.http) = { get: "/v1/b/{id}" }; } }
        "#;
        let descriptor = descriptor_set(TWO_SERVICES);
        let out = super::ScratchDir::new("openapi_merge");
        assert!(!out.join("shared.openapi.json").exists());

        Generator::builder()
            .emit_tonic_bridge(false)
            .emit_openapi_spec(Some(OpenApiInfo::new("Shared", "v1")))
            .build()
            .add_all(ServiceDefinition::from_fds(&descriptor, &DescriptorOptions::new()).expect("decode"))
            .write(&out)
            .expect("writes");

        let spec = std::fs::read_to_string(out.join("shared.openapi.json")).expect("merged spec exists");
        assert!(spec.contains("/v1/a/{id}"), "service A path present: {spec}");
        assert!(spec.contains("/v1/b/{id}"), "service B path present: {spec}");
    }

    #[cfg(feature = "build-openapi")]
    #[test]
    fn write_merges_different_verbs_on_one_openapi_path_and_rejects_duplicate_verb() {
        use rest_over_grpc::build::OpenApiInfo;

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
        let out = super::ScratchDir::new("openapi_verbs");
        assert!(!out.join("shared.openapi.json").exists());
        let mut generator = Generator::builder()
            .emit_tonic_bridge(false)
            .emit_openapi_spec(Some(OpenApiInfo::new("Shared", "v1")))
            .build();
        generator.add_all(services[..2].to_vec());
        generator.write(&out).unwrap();
        let spec: serde_json::Value = serde_json::from_slice(&std::fs::read(out.join("shared.openapi.json")).unwrap()).unwrap();
        assert_eq!(spec["paths"]["/v1/items/{id}"]["get"]["operationId"], "Get");
        assert_eq!(spec["paths"]["/v1/items/{id}"]["delete"]["operationId"], "Delete");
        generator.add(services[2].clone());
        let error = generator.write(&out).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
        assert!(error.to_string().contains("get /v1/items/{id}"));
    }

    #[cfg(feature = "build-openapi")]
    #[test]
    fn generate_reports_conflicting_operations_in_one_service() {
        use rest_over_grpc::build::OpenApiInfo;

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

    #[cfg(feature = "build-openapi")]
    #[test]
    fn generate_exposes_the_openapi_spec_per_service() {
        use rest_over_grpc::build::{HttpRule, OpenApiInfo};
        use routerama::HttpMethod;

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
}
