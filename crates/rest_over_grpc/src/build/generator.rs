// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::path::Path;

use foldhash::{HashMap, HashMapExt};
use proc_macro2::TokenStream;

#[cfg(any(test, feature = "build-openapi"))]
use super::OpenApiInfo;
use super::generator_builder::GeneratorBuilder;
use super::generator_output::GeneratedOutput;
use super::service_definition::{ServiceDefinition, generate_transcoder, prost_identifier, rust_module_segments};
use super::{DescriptorError, DescriptorOptions};

/// Code-generation options applied by a [`Generator`] when rendering each
/// [`ServiceDefinition`].
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct CodegenOptions {
    /// Emit the `tonic` server-trait bridge for each service.
    pub(crate) emit_tonic: bool,
}

/// Collects [`ServiceDefinition`]s and emits generated code.
///
/// # Examples
///
/// Common `build.rs` flow:
///
/// ```no_run
/// # #[cfg(feature = "build")]
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use rest_over_grpc::build::{DescriptorOptions, Generator, ServiceDefinition};
///
/// let descriptor_set = std::fs::read("target/file_descriptor_set.bin")?;
/// let options = DescriptorOptions::new().package(".library");
///
/// Generator::new()
///     .add_all(ServiceDefinition::from_fds(&descriptor_set, &options)?)
///     .write(std::env::var("OUT_DIR")?)?;
/// # Ok(())
/// # }
/// # #[cfg(not(feature = "build"))]
/// # fn main() {}
/// ```
#[derive(Debug, Clone)]
pub struct Generator {
    pub(crate) services: Vec<ServiceDefinition>,
    pub(crate) emit_tonic: bool,
    #[cfg(any(test, feature = "build-openapi"))]
    pub(crate) openapi: Option<OpenApiInfo>,
}

impl Default for Generator {
    fn default() -> Self {
        Self {
            services: Vec::new(),
            emit_tonic: true,
            #[cfg(any(test, feature = "build-openapi"))]
            openapi: None,
        }
    }
}

impl Generator {
    /// Creates an empty generator with the default code-generation options: the
    /// `tonic` bridge emitted, and no OpenAPI document. Use
    /// [`builder`](Self::builder) to change either of those.
    #[must_use]
    // #[gamma::skip(fn_value.default, reason = "Both the original and the mutation call Generator::default()")]
    pub fn new() -> Self {
        Self::default()
    }

    /// Starts building a generator, so the code-generation options (the `tonic`
    /// bridge and OpenAPI output) can be configured before
    /// [`GeneratorBuilder::build`] produces the [`Generator`].
    #[must_use]
    // #[gamma::skip(fn_value.default, reason = "Both the original and the mutation call GeneratorBuilder::default()")]
    pub fn builder() -> GeneratorBuilder {
        GeneratorBuilder::default()
    }

    /// Adds one service definition.
    ///
    /// Returns `&mut Self` so calls can be chained.
    pub fn add(&mut self, service: ServiceDefinition) -> &mut Self {
        self.services.push(service);
        self
    }

    /// Adds every service definition from an iterator.
    ///
    /// Returns `&mut Self` so calls can be chained.
    pub fn add_all(&mut self, services: impl IntoIterator<Item = ServiceDefinition>) -> &mut Self {
        self.services.extend(services);
        self
    }

    /// The code-generation options configured on this generator.
    fn codegen_options(&self) -> CodegenOptions {
        CodegenOptions {
            emit_tonic: self.emit_tonic,
        }
    }

    /// The configured OpenAPI document metadata, if any.
    #[cfg(test)]
    pub(crate) fn openapi_info(&self) -> Option<&OpenApiInfo> {
        self.openapi.as_ref()
    }

    /// Renders all collected services, returning the top-level `Transcoder`
    /// code and one [`GeneratedOutput`] per service.
    ///
    /// When tonic bridge generation is enabled via
    /// [`GeneratorBuilder::emit_tonic_bridge`] and at least one service is
    /// present, the top-level stream includes `Transcoder::from_tonic` and its
    /// builder. Callers assembling the returned streams manually must include
    /// each [`GeneratedOutput::tonic_bridge`] alongside its service trait, or
    /// disable tonic output with `emit_tonic_bridge(false)` for REST-only
    /// builds.
    ///
    /// Each optional OpenAPI document is rendered independently. Use
    /// [`write`](Self::write) to combine services and check module-wide conflicts.
    ///
    /// # Errors
    ///
    /// Returns [`std::io::ErrorKind::InvalidInput`] for an invalid service name,
    /// duplicate generated trait names in one Rust module, or conflicting operations
    /// within a service's OpenAPI document.
    pub fn generate(&self) -> std::io::Result<(TokenStream, Vec<GeneratedOutput>)> {
        let (transcoder, outputs) = self.generate_code()?;
        #[cfg(any(test, feature = "build-openapi"))]
        if let Some(info) = &self.openapi {
            let outputs = outputs
                .into_iter()
                .zip(&self.services)
                .map(|(output, service)| Ok(output.with_openapi_spec(service.openapi_spec(info)?)))
                .collect::<std::io::Result<Vec<_>>>()?;
            return Ok((transcoder, outputs));
        }
        Ok((transcoder, outputs))
    }

    fn generate_code(&self) -> std::io::Result<(TokenStream, Vec<GeneratedOutput>)> {
        let mut traits = HashMap::new();
        for service in &self.services {
            service.validate_name()?;
            let module = service.module_name();
            let name = service.trait_name();
            let key = (rust_module_segments(module).collect::<Vec<_>>(), prost_identifier(name));
            if let Some((first_module, first)) = traits.insert(key, (module, name)) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    format!(
                        "services `{first}` in `{first_module}` and `{name}` in `{module}` both generate trait `{}` in the same Rust module",
                        prost_identifier(name)
                    ),
                ));
            }
        }
        let options = self.codegen_options();
        let outputs = self
            .services
            .iter()
            .map(|service| {
                let service_trait = service.trait_code();
                let tonic_bridge = options.emit_tonic.then(|| service.tonic_bridge());
                GeneratedOutput::new(
                    service.module_name().to_owned(),
                    service.trait_name().to_owned(),
                    service_trait,
                    tonic_bridge,
                )
            })
            .collect();
        let transcoder = generate_transcoder(&self.services, options.emit_tonic);
        Ok((transcoder, outputs))
    }

    /// Writes one `{module}.rest.rs` file per module into `out_dir` and a
    /// top-level `transcoder.rest.rs`.
    ///
    /// When OpenAPI output is enabled, it also writes a `{module}.openapi.json`
    /// for each module with descriptor-decoded services. Path parameter names
    /// and operation IDs are finalized for the combined document.
    ///
    /// Include each `{module}.rest.rs` beside the generated message and serde
    /// files for that proto package. Include `transcoder.rest.rs` at a scope
    /// where those package modules are visible. The crate-level
    /// [quick start](crate#quick-start-bridge-an-existing-tonic-service) shows the
    /// complete layout.
    ///
    /// # Errors
    ///
    /// Returns [`std::io::ErrorKind::InvalidInput`] for invalid service names,
    /// duplicate generated trait names in a Rust module, conflicting OpenAPI
    /// operations, or incompatible component schemas in a module. Module stems
    /// must not differ only in ASCII case or match the reserved `transcoder`
    /// stem in any ASCII case, regardless of the filesystem.
    /// Also returns an error if a generated file cannot be written.
    pub fn write(&self, out_dir: impl AsRef<Path>) -> std::io::Result<()> {
        self.write_with(out_dir, &mut |path, bytes| std::fs::write(path, bytes))
    }

    /// Separates rendering from file I/O so write failures can be tested at
    /// each output stage without depending on filesystem permissions.
    fn write_with(&self, out_dir: impl AsRef<Path>, writer: &mut impl FnMut(&Path, &[u8]) -> std::io::Result<()>) -> std::io::Result<()> {
        write_files(self.render_files()?, out_dir.as_ref(), writer)
    }

    fn render_files(&self) -> std::io::Result<Vec<(String, String)>> {
        let (transcoder, outputs) = self.generate_code()?;
        let mut rendered = render_modules(outputs)?;
        #[cfg(any(test, feature = "build-openapi"))]
        if let Some(info) = &self.openapi {
            let mut modules: Vec<(&str, super::openapi::Builder)> = Vec::new();
            for service in &self.services {
                let Some(model) = &service.openapi else { continue };
                if let Some((_, document)) = modules.iter_mut().find(|(name, _)| *name == service.module_name()) {
                    document.merge(model)?;
                } else {
                    modules.push((service.module_name(), model.clone()));
                }
            }
            for (module, document) in modules {
                rendered.push((format!("{module}.openapi.json"), document.into_json(info)?));
            }
        }
        rendered.push(("transcoder.rest.rs".to_owned(), transcoder.to_string()));
        Ok(rendered)
    }
}

fn write_files(
    files: Vec<(String, String)>,
    out_dir: &Path,
    writer: &mut impl FnMut(&Path, &[u8]) -> std::io::Result<()>,
) -> std::io::Result<()> {
    for (file_name, contents) in files {
        writer(&out_dir.join(file_name), contents.as_bytes())?;
    }
    Ok(())
}

fn render_modules(outputs: Vec<GeneratedOutput>) -> std::io::Result<Vec<(String, String)>> {
    let mut by_module: Vec<(String, String)> = Vec::new();
    for output in outputs {
        if output.module_name().eq_ignore_ascii_case("transcoder") {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!(
                    "module `{}` conflicts with the dispatcher file `transcoder.rest.rs`",
                    output.module_name()
                ),
            ));
        }
        let mut code = output.service_trait().to_string();
        if let Some(bridge) = output.tonic_bridge() {
            code.push('\n');
            code.push_str(&bridge.to_string());
        }
        if let Some((module, existing)) = by_module.iter_mut().find(|(m, _)| m.eq_ignore_ascii_case(output.module_name())) {
            if module != output.module_name() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    format!("module stems `{module}` and `{}` differ only in ASCII case", output.module_name()),
                ));
            }
            existing.push('\n');
            existing.push_str(&code);
        } else {
            by_module.push((output.module_name().to_owned(), code));
        }
    }

    Ok(by_module
        .into_iter()
        .map(|(module, code)| (format!("{module}.rest.rs"), code))
        .collect())
}

#[test]
fn rendered_module_keeps_each_bridge_and_service_separator() {
    let first = quote::quote!(
        trait First {}
    );
    let bridge = quote::quote!(
        struct FirstBridge;
    );
    let second = quote::quote!(
        trait Second {}
    );
    let first_output = GeneratedOutput::new("shared".to_owned(), "First".to_owned(), first.clone(), Some(bridge.clone()));
    let second_output = GeneratedOutput::new("shared".to_owned(), "Second".to_owned(), second.clone(), None);
    #[cfg(any(test, feature = "build-openapi"))]
    {
        assert_eq!(first_output.openapi_spec(), None);
        assert_eq!(second_output.openapi_spec(), None);
    }
    let rendered = render_modules(vec![first_output, second_output]).unwrap();
    assert_eq!(rendered, [("shared.rest.rs".to_owned(), format!("{first}\n{bridge}\n{second}")),]);
}

/// Reads the `google.api.http` annotations from an encoded `FileDescriptorSet`
/// and writes the generated REST service code into `out_dir`, one
/// `{module}.rest.rs` file per proto package.
///
/// This is the batteries-included form of the common `build.rs` flow, using the
/// default options: every annotated service is decoded and the `tonic` bridge is
/// emitted. For anything else — a package filter, disabling the `tonic` bridge,
/// or OpenAPI output — use [`Generator`] and [`ServiceDefinition::from_fds`]
/// directly. It is equivalent to:
///
/// ```no_run
/// # #[cfg(feature = "build")]
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// # use rest_over_grpc::build::{DescriptorOptions, Generator, ServiceDefinition};
/// # let descriptor_set = std::fs::read("target/file_descriptor_set.bin")?;
/// # let out_dir = std::env::var("OUT_DIR")?;
/// Generator::new()
///     .add_all(ServiceDefinition::from_fds(
///         &descriptor_set,
///         &DescriptorOptions::new(),
///     )?)
///     .write(out_dir)?;
/// # Ok(())
/// # }
/// # #[cfg(not(feature = "build"))]
/// # fn main() {}
/// ```
///
/// The descriptor set must also be used to generate the protobuf messages and
/// proto3-JSON serde implementations; this function generates only the REST
/// service trait, optional `tonic` bridge, and transcoder.
///
/// # Examples
///
/// ```no_run
/// # #[cfg(feature = "build")]
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use rest_over_grpc::build::compile_fds;
///
/// let descriptor_set = std::fs::read("target/file_descriptor_set.bin")?;
///
/// compile_fds(&descriptor_set, std::env::var("OUT_DIR")?)?;
/// # Ok(())
/// # }
/// # #[cfg(not(feature = "build"))]
/// # fn main() {}
/// ```
///
/// # Errors
///
/// Returns a [`DescriptorError`] if the descriptor bytes cannot be decoded,
/// an annotation is invalid, request fields share a proto or JSON spelling,
/// or a query-reachable message has a JSON field name containing `.` (see
/// [`ServiceDefinition`]). Invalid service names, duplicate Rust trait paths,
/// package stems differing only in ASCII case, and the reserved package stem
/// `transcoder` (ASCII case-insensitive) fail before writing. Only failures
/// writing generated files set [`DescriptorError::is_io`].
#[cfg(any(test, feature = "build"))]
pub fn compile_fds(descriptor_set: impl AsRef<[u8]>, out_dir: impl AsRef<Path>) -> Result<(), DescriptorError> {
    let mut generator = Generator::new();
    generator.add_all(ServiceDefinition::from_fds(descriptor_set.as_ref(), &DescriptorOptions::new())?);
    let files = generator.render_files().map_err(DescriptorError::generation)?;
    write_files(files, out_dir.as_ref(), &mut |path, bytes| std::fs::write(path, bytes)).map_err(DescriptorError::io)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[cfg_attr(
        miri,
        ignore = "full descriptor-to-code generation exceeds the Miri budget; native and cargo careful cover generation"
    )]
    #[test]
    fn case_only_module_collisions_fail_before_any_write() {
        let mut books = ServiceDefinition::new("Books", None);
        books.set_module_name("Catalog");
        let mut shelves = ServiceDefinition::new("Shelves", None);
        shelves.set_module_name("catalog");
        let error = Generator::new()
            .add_all([books, shelves])
            .write_with("unused", &mut |_, _| panic!("unexpected write"))
            .unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
        assert_eq!(error.to_string(), "module stems `Catalog` and `catalog` differ only in ASCII case");
    }

    #[test]
    fn invalid_names_fail_before_writing() {
        use crate::build::service_definition::InvalidServiceName;

        for (name, module) in [("Bad Name", "safe"), ("Good", "Transcoder")] {
            let mut service = ServiceDefinition::new(name, None);
            service.set_module_name(module);
            let error = Generator::new()
                .add(service)
                .write_with("unused", &mut |_, _| panic!("unexpected write"))
                .unwrap_err();
            assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
            if name == "Bad Name" {
                assert_eq!(error.get_ref().unwrap().downcast_ref::<InvalidServiceName>().unwrap().name, name);
            }
        }
    }

    #[cfg(any(test, feature = "build-openapi"))]
    #[cfg_attr(
        miri,
        ignore = "full descriptor-to-code generation exceeds the Miri budget; native and cargo careful cover generation"
    )]
    #[test]
    fn render_failure_returns_before_invoking_any_output_writer() {
        use prost_types::{DescriptorProto, FileDescriptorProto, FileDescriptorSet};

        use crate::build::openapi::Builder;
        use crate::build::route::Route;
        use crate::build::{RequestBody, ResponseBody};

        let pool = prost_reflect::DescriptorPool::from_file_descriptor_set(FileDescriptorSet {
            file: vec![FileDescriptorProto {
                name: Some("empty.proto".to_owned()),
                message_type: vec![DescriptorProto {
                    name: Some("Empty".to_owned()),
                    ..Default::default()
                }],
                ..Default::default()
            }],
        })
        .unwrap();
        let input = pool.get_message_by_name("Empty").unwrap();
        let service = |name: &str, routes: &[(&str, &str)]| {
            let mut openapi = Builder::for_service(name);
            for &(rpc, path) in routes {
                let route = Route::new(
                    rpc.to_owned(),
                    routerama::HttpMethod::GET,
                    path.to_owned(),
                    RequestBody::None,
                    ResponseBody::Whole,
                );
                openapi.add_operation(&route, &input, &input, false, 0);
            }
            let mut definition = ServiceDefinition::new(name, None);
            definition.set_module_name("fixture");
            definition.set_openapi(openapi);
            definition
        };
        let mut generator = Generator::builder()
            .emit_openapi_spec(Some(OpenApiInfo::new("fixture", "v1")))
            .build();
        generator.add(ServiceDefinition::new("Manual", None));
        let mut first_only = generator.clone();
        generator.add(service("Fixture", &[("Fetch", "/pets/{id}")]));
        let (_, outputs) = generator.generate().unwrap();
        let mut spec = None;
        generator
            .write_with("unused", &mut |path, bytes| {
                if path.ends_with("fixture.openapi.json") {
                    spec = Some(bytes.to_vec());
                }
                Ok(())
            })
            .unwrap();
        assert_eq!(spec.unwrap(), outputs[1].openapi_spec().unwrap().as_bytes());
        let assert_conflict = |generator: &Generator| {
            let error = generator
                .write_with("unused", &mut |_, _| panic!("conflict must precede writes"))
                .unwrap_err();
            assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
            assert!(!error.to_string().is_empty());
        };

        // Only merging the two services reveals the equivalent GET templates.
        assert_conflict(generator.clone().add(service("Second", &[("Fetch", "/pets/{name}")])));

        // Exact duplicates in the second model fail during merge; in the first alone, during rendering.
        let duplicates = [("Fetch", "/same"), ("Lookup", "/same")];
        assert_conflict(generator.add(service("Second", &duplicates)));
        assert_conflict(first_only.add(service("Fixture", &duplicates)));
        // A conflict already present in the destination must also fail before merging another service.
        assert_conflict(first_only.add(service("Second", &[("List", "/other")])));
    }

    #[test]
    fn new_and_default_builder_share_the_defaults() {
        for generator in [Generator::new(), Generator::builder().build()] {
            let options = generator.codegen_options();
            assert!(options.emit_tonic);
            #[cfg(any(test, feature = "build-openapi"))]
            assert!(generator.openapi_info().is_none());
        }
    }

    #[test]
    fn emit_tonic_bridge_toggles_the_tonic_option() {
        assert!(Generator::builder().emit_tonic_bridge(true).build().codegen_options().emit_tonic);
        assert!(!Generator::builder().emit_tonic_bridge(false).build().codegen_options().emit_tonic);
    }

    #[cfg(any(test, feature = "build-openapi"))]
    #[test]
    fn emit_openapi_spec_stores_the_optional_info() {
        let none = Generator::builder().emit_openapi_spec(None).build();
        assert!(none.openapi_info().is_none());

        let some = Generator::builder()
            .emit_openapi_spec(Some(OpenApiInfo::new("Title", "v3")))
            .build();
        let info = some.openapi_info().expect("openapi info stored");
        assert_eq!(info.title(), "Title");
        assert_eq!(info.version(), "v3");
    }

    #[cfg_attr(
        miri,
        ignore = "full descriptor-to-code generation exceeds the Miri budget; native and cargo careful cover generation"
    )]
    #[test]
    fn write_propagates_failure_from_each_output() {
        let mut service = ServiceDefinition::new("Library", None);
        service.add_method(
            super::super::HttpRule::new(
                "Get",
                routerama::HttpMethod::GET,
                http_path_template::PathTemplate::parse("/v1/library", http_path_template::Grammar::default()).unwrap(),
            ),
            "crate::Req",
            "crate::Resp",
            None,
        );
        #[cfg(any(test, feature = "build-openapi"))]
        service.set_openapi(super::super::openapi::Builder::default());
        #[cfg(not(any(test, feature = "build-openapi")))]
        let mut generator = Generator::new();
        #[cfg(any(test, feature = "build-openapi"))]
        let mut generator = Generator::builder()
            .emit_openapi_spec(Some(OpenApiInfo::new("Library", "v1")))
            .build();
        generator.add(service);
        #[cfg(any(test, feature = "build-openapi"))]
        let writes = 3;
        #[cfg(not(any(test, feature = "build-openapi")))]
        let writes = 2;
        for fail_at in 0..writes {
            let mut index = 0;
            let error = generator
                .write_with("target", &mut |_, _| {
                    let current = index;
                    index += 1;
                    if current == fail_at {
                        Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "injected write failure"))
                    } else {
                        Ok(())
                    }
                })
                .unwrap_err();
            assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
            assert_eq!(index, fail_at + 1);
        }
    }

    #[cfg_attr(
        miri,
        ignore = "full descriptor-to-code generation exceeds the Miri budget; native and cargo careful cover generation"
    )]
    #[test]
    fn merged_openapi_uses_one_template_and_unique_ids_across_services_and_bindings() {
        use std::collections::BTreeSet;

        use prost_types::{DescriptorProto, FileDescriptorProto, FileDescriptorSet};
        use routerama::HttpMethod;
        use serde_json::Value;

        use crate::build::openapi::Builder;
        use crate::build::route::Route;
        use crate::build::{RequestBody, ResponseBody};

        let pool = prost_reflect::DescriptorPool::from_file_descriptor_set(FileDescriptorSet {
            file: vec![FileDescriptorProto {
                name: Some("shared.proto".to_owned()),
                message_type: vec![DescriptorProto {
                    name: Some("Reply".to_owned()),
                    ..Default::default()
                }],
                ..Default::default()
            }],
        })
        .unwrap();
        let message = pool.get_message_by_name("Reply").unwrap();
        let mut generator = Generator::builder().emit_openapi_spec(Some(OpenApiInfo::new("Pets", "v1"))).build();
        for (service_name, method, path, alias) in [
            ("First", HttpMethod::GET, "/pets/{id}", "/first"),
            ("Second", HttpMethod::DELETE, "/pets/{name}", "/second"),
        ] {
            let mut builder = Builder::for_service(service_name);
            for (index, binding) in [path, alias].into_iter().enumerate() {
                let route = Route::new(
                    "Lookup".to_owned(),
                    method.clone(),
                    binding.to_owned(),
                    RequestBody::None,
                    ResponseBody::Whole,
                );
                builder.add_operation(&route, &message, &message, false, index);
            }
            let mut service = ServiceDefinition::new(service_name, None);
            service.set_module_name("shared");
            service.set_openapi(builder);
            generator.add(service);
        }
        let render = || {
            let mut document = Value::Null;
            generator
                .write_with("unused", &mut |path, bytes| {
                    if path.ends_with("shared.openapi.json") {
                        document = serde_json::from_slice(bytes).unwrap();
                    }
                    Ok(())
                })
                .unwrap();
            document
        };
        let document = render();
        assert_eq!(document, render());
        let paths = document["paths"].as_object().unwrap();
        assert_eq!(paths.len(), 3);
        for method in ["get", "delete"] {
            assert_eq!(paths["/pets/{id}"][method]["parameters"][0]["name"], "id");
        }
        let ids: Vec<_> = paths
            .values()
            .flat_map(|item| item.as_object().unwrap().values())
            .map(|op| op["operationId"].as_str().unwrap())
            .collect();
        assert_eq!(ids.len(), 4);
        assert_eq!(paths["/pets/{id}"]["get"]["operationId"], "First.Lookup");
        assert_eq!(paths["/pets/{id}"]["delete"]["operationId"], "Second.Lookup");
        assert_eq!(paths["/first"]["get"]["operationId"], "First.Lookup.2");
        assert_eq!(paths["/second"]["delete"]["operationId"], "Second.Lookup.2");
        assert_eq!(ids.iter().collect::<BTreeSet<_>>().len(), ids.len());
    }

    #[cfg_attr(
        miri,
        ignore = "full descriptor-to-code generation exceeds the Miri budget; native and cargo careful cover generation"
    )]
    #[test]
    fn bridges_with_matching_snake_case_names_scope_their_converters() {
        let mut first = ServiceDefinition::new("FooBar", None);
        first.set_module_name("shared");
        let mut second = ServiceDefinition::new("Foo_Bar", None);
        second.set_module_name("shared");

        let mut generated = String::new();
        Generator::new()
            .add(first)
            .add(second)
            .write_with("target", &mut |path, bytes| {
                if path.ends_with("shared.rest.rs") {
                    generated = String::from_utf8(bytes.to_vec()).unwrap();
                }
                Ok(())
            })
            .unwrap();

        let file = syn::parse_file(&generated).unwrap();
        assert!(!file.items.iter().any(|item| matches!(item, syn::Item::Fn(_))));
        let bridge_modules: Vec<_> = file
            .items
            .iter()
            .filter_map(|item| if let syn::Item::Mod(module) = item { Some(module) } else { None })
            .collect();
        assert_eq!(bridge_modules.len(), 2);
        assert_eq!(bridge_modules[0].ident, "__rest_over_grpc_bridge_FooBar");
        assert_eq!(bridge_modules[1].ident, "__rest_over_grpc_bridge_Foo_Bar");
        for module in bridge_modules {
            let items = &module.content.as_ref().unwrap().1;
            assert!(items.iter().any(|item| matches!(item, syn::Item::Struct(_))));
            assert!(items.iter().any(|item| matches!(item, syn::Item::Impl(implementation)
                if implementation.items.iter().any(|item| matches!(item, syn::ImplItem::Fn(method)
                    if method.sig.ident.to_string().contains("convert_status"))))));
        }
    }
}
