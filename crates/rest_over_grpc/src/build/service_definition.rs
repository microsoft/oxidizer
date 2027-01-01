// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use foldhash::{HashSet, HashSetExt};
use http_path_template::{PathTemplate, Segment};
use proc_macro2::{Ident, Span, TokenStream, TokenTree};
use quote::quote;

#[cfg(any(test, feature = "build-openapi"))]
use super::OpenApiInfo;
use super::emit::generate_router_with_visibility;
use super::http_rule::{HttpRule, ScopedTypePath};
use super::request_body::RequestBody;
use super::response_body::ResponseBody;
use super::route::Route;
use super::service_method::{QueryFields, QueryTransitionKind, ServiceMethod};
use super::{DescriptorError, DescriptorOptions};

/// Defines an individual REST service and its mapping to an existing gRPC service.
///
/// Build one by hand with [`new`](Self::new) + [`add_method`](Self::add_method),
/// or decode a batch from a `.proto` file descriptor set with
/// [`from_fds`](Self::from_fds).
///
/// For manual registrations, ensure that distinct request fields in the same
/// message have distinct names after converting `snake_case` to `lowerCamelCase`.
/// This applies to aliases and custom JSON names too. Reserve `.` for nested
/// query paths; do not use it in JSON names. Manual registrations treat
/// nested keys as message field names.
///
/// [`from_fds`](Self::from_fds) matches exact proto and JSON names, checks
/// for conflicting spellings in all nested request messages (including list
/// elements), and treats protobuf map keys literally. It rejects `.` in JSON
/// names only in messages reachable by a query path. A query path cannot
/// enter a repeated field's elements.
///
/// # Examples
///
/// ```
/// use http_path_template::{Grammar, PathTemplate};
/// use rest_over_grpc::build::{Generator, HttpRule, ServiceDefinition};
/// use routerama::HttpMethod;
///
/// let rule = HttpRule::new(
///     "CreateShelf",
///     HttpMethod::POST,
///     PathTemplate::parse("/v1/shelves", Grammar::default()).expect("valid path template"),
/// );
///
/// let mut library = ServiceDefinition::new("LibraryService", None);
/// library.add_method(
///     rule,
///     "crate::pb::CreateShelfRequest",
///     "crate::pb::Shelf",
///     None,
/// );
///
/// let (_transcoder, generated) = Generator::new()
///     .add(library)
///     .generate()
///     .expect("generation succeeds");
/// assert!(
///     generated[0]
///         .service_trait()
///         .to_string()
///         .contains("pub trait LibraryService")
/// );
/// ```
#[derive(Debug, Clone)]
pub struct ServiceDefinition {
    trait_name: String,
    module: String,
    doc: Option<String>,
    pub(super) methods: Vec<ServiceMethod>,
    // OpenAPI schema state, populated only by `from_fds` (from a
    // `FileDescriptorSet`); there is no manual API to set it.
    #[cfg(any(test, feature = "build-openapi"))]
    pub(super) openapi: Option<super::openapi::Builder>,
}

#[ohno::error]
#[display("invalid service name `{name}`: expected a Rust identifier with a snake-case spelling and no `r#` prefix")]
pub(super) struct InvalidServiceName {
    pub(super) name: String,
}

impl ServiceDefinition {
    /// Creates an empty definition for a REST service.
    ///
    /// `trait_name` registers the service name. Supply a single Rust identifier
    /// without an `r#` prefix. [`Generator::generate`](super::Generator::generate)
    /// rejects invalid names and names without a snake-case spelling. It converts
    /// keywords to valid trait identifiers: `type` becomes `r#type`, while
    /// `Self` becomes `Self_`.
    ///
    /// `doc` documents the generated trait, applied verbatim (one `#[doc]` per
    /// line); `None` emits no doc comment.
    ///
    /// The output module defaults to the snake-cased trait name; override it with
    /// [`set_module_name`](Self::set_module_name).
    ///
    /// # Examples
    ///
    /// ```
    /// use rest_over_grpc::build::ServiceDefinition;
    ///
    /// let library = ServiceDefinition::new("LibraryService", None);
    /// assert_eq!(library.trait_name(), "LibraryService");
    /// ```
    #[must_use]
    pub fn new(trait_name: impl Into<String>, doc: Option<String>) -> Self {
        let trait_name = trait_name.into();
        let module = to_snake_case(&trait_name);
        Self {
            trait_name,
            module,
            doc,
            methods: Vec::new(),
            #[cfg(any(test, feature = "build-openapi"))]
            openapi: None,
        }
    }

    /// Overrides the module name used to group this service's generated code into
    /// an output file (`{module}.rest.rs`).
    ///
    /// Defaults to the snake-cased trait
    /// name.
    ///
    /// Returns `&mut Self` so calls can be chained.
    pub fn set_module_name(&mut self, module: impl Into<String>) -> &mut Self {
        self.module = module.into();
        self
    }

    /// Returns the registered service name, not the sanitized Rust trait identifier.
    #[must_use]
    pub fn trait_name(&self) -> &str {
        &self.trait_name
    }

    pub(crate) fn validate_name(&self) -> std::io::Result<()> {
        let name = self.trait_name();
        if !name.starts_with("r#")
            && name.parse::<TokenStream>().is_ok_and(|tokens| {
                let mut tokens = tokens.into_iter();
                matches!(tokens.next(), Some(TokenTree::Ident(value)) if value == name)
            })
            && !to_snake_case(name).is_empty()
        {
            return Ok(());
        }
        Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, InvalidServiceName::new(name)))
    }

    /// The module name used to group this service's output file.
    #[must_use]
    pub fn module_name(&self) -> &str {
        &self.module
    }

    /// Stores this service's OpenAPI schema state, built from a
    /// `FileDescriptorSet` by [`from_fds`](Self::from_fds). There is no public
    /// API to set this; it is available only for descriptor-decoded services.
    #[cfg(any(test, feature = "build-openapi"))]
    pub(crate) fn set_openapi(&mut self, openapi: super::openapi::Builder) {
        self.openapi = Some(openapi);
    }

    /// Renders this service's OpenAPI 3.1 document (as pretty-printed JSON) using
    /// `info` for the title, version, and servers, or `None` if the service
    /// carries no OpenAPI state (i.e. it was not decoded from a descriptor).
    #[cfg(any(test, feature = "build-openapi"))]
    pub(crate) fn openapi_spec(&self, info: &OpenApiInfo) -> std::io::Result<Option<String>> {
        self.openapi.as_ref().map(|builder| builder.render(info)).transpose()
    }

    /// Registers one REST RPC on the service.
    ///
    /// Relative request and response type paths resolve from the service module.
    /// If a manual `self::Input` registration previously referred to a type next
    /// to the dispatcher, use its crate path instead, such as `crate::Input`.
    ///
    /// Enum paths passed to [`HttpRule::path_field_enum`] instead resolve from
    /// the transcoder's scope. If you previously relied on a service module
    /// such as `catalog` to qualify `path_field_enum("state", "State")`,
    /// use `path_field_enum("state", "crate::catalog::State")` instead.
    ///
    /// Returns `&mut Self` so calls can be chained or issued in a loop.
    ///
    /// # Examples
    ///
    /// ```
    /// use http_path_template::{Grammar, PathTemplate};
    /// use rest_over_grpc::build::{Generator, HttpRule, ServiceDefinition};
    /// use routerama::HttpMethod;
    ///
    /// let rule = HttpRule::new(
    ///     "GetShelf",
    ///     HttpMethod::GET,
    ///     PathTemplate::parse("/v1/shelves/{shelf}", Grammar::default())
    ///         .expect("valid path template"),
    /// );
    /// let mut generator = ServiceDefinition::new("LibraryService", None);
    /// generator.add_method(rule, "crate::pb::GetShelfRequest", "crate::pb::Shelf", None);
    ///
    /// let (_transcoder, generated) = Generator::new()
    ///     .add(generator)
    ///     .generate()
    ///     .expect("generation succeeds");
    /// assert!(
    ///     generated[0]
    ///         .service_trait()
    ///         .to_string()
    ///         .contains("get_shelf")
    /// );
    /// ```
    pub fn add_method(
        &mut self,
        rule: HttpRule,
        request_type: impl Into<String>,
        response_type: impl Into<String>,
        doc: Option<String>,
    ) -> &mut Self {
        self.methods.push(ServiceMethod::new(
            rule,
            ScopedTypePath::Service(request_type.into()),
            response_type,
            false,
            doc,
            None,
        ));
        self
    }

    /// Registers one server-streaming REST RPC on the service.
    ///
    /// Like [`add_method`](Self::add_method), but the generated handler yields a
    /// `ResponseStream`.
    pub fn add_server_streaming_method(
        &mut self,
        rule: HttpRule,
        request_type: impl Into<String>,
        response_type: impl Into<String>,
        doc: Option<String>,
    ) -> &mut Self {
        self.methods.push(ServiceMethod::new(
            rule,
            ScopedTypePath::Service(request_type.into()),
            response_type,
            true,
            doc,
            None,
        ));
        self
    }

    /// Decodes every annotated service in a `.proto` file descriptor set into a
    /// [`ServiceDefinition`].
    ///
    /// # Errors
    ///
    /// Returns a [`DescriptorError`] if descriptor processing fails, including
    /// when two request fields share a proto or JSON name.
    #[cfg(any(test, feature = "build"))]
    pub fn from_fds(descriptor_set: impl AsRef<[u8]>, options: &DescriptorOptions) -> Result<Vec<Self>, DescriptorError> {
        super::descriptor::definitions_from_descriptor(descriptor_set.as_ref(), options)
    }

    /// Renders the combined trait, bridge, and transcoder for tests.
    #[cfg(test)]
    pub(crate) fn generate(&self, options: super::generator::CodegenOptions) -> TokenStream {
        let trait_code = self.trait_code();
        let bridge = if options.emit_tonic {
            self.tonic_bridge()
        } else {
            quote! {}
        };
        let transcoder = generate_transcoder(std::slice::from_ref(self), options.emit_tonic);
        quote! {
            #trait_code
            #bridge
            #transcoder
        }
    }

    /// Emits the `tonic` bridge for a service implemented against a `tonic`
    /// server trait.
    ///
    /// The emitted wrapper requires either an explicit REST authorization guard
    /// or acknowledgment that authorization is enforced before the transcoder.
    /// Calling a tonic server trait directly does not run tonic interceptors.
    /// Route matching and bounded request decoding happen before the generated
    /// service method invokes its guard. Tonic status details are forwarded as
    /// labeled base64 JSON objects; status metadata is forwarded as response
    /// headers for unary/init errors. Once stream headers are committed,
    /// item-error metadata is instead carried in labeled JSON details.
    #[expect(
        clippy::too_many_lines,
        reason = "one generated bridge contains constructors, status conversion, and handler arms"
    )]
    pub(crate) fn tonic_bridge(&self) -> TokenStream {
        let our_trait = ident(&self.trait_name);
        let snake = to_snake_case(&self.trait_name);
        let tonic_trait_name = prost_type_identifier(&self.trait_name);
        let tonic_module = tonic_snake_case(&tonic_trait_name);
        let tonic_trait = type_path(&format!("super::{tonic_module}_server::{tonic_trait_name}"));
        let convert_status = ident(&format!("__rest_over_grpc_{snake}_convert_status"));
        let convert_stream_status = ident(&format!("__rest_over_grpc_{snake}_convert_stream_status"));

        let arms = self.methods.iter().map(|m| {
            let fn_ident = ident(&to_snake_case(m.rpc()));
            let req_ty = bridge_type_path(m.request_type());
            let resp_ty = bridge_type_path(m.response_type());

            if m.server_streaming() {
                // Map both initiation and per-item tonic errors.
                return quote! {
                    async fn #fn_ident(
                        &self,
                        request: #req_ty,
                        cx: &mut ::rest_over_grpc::handling::Context,
                    ) -> ::core::result::Result<
                        ::rest_over_grpc::handling::ResponseStream<#resp_ty>,
                        ::rest_over_grpc::handling::Status,
                    > {
                        let mut __request = ::tonic::Request::new(request);
                        *__request.metadata_mut() =
                            ::tonic::metadata::MetadataMap::from_headers(cx.take_request_headers());
                        *__request.extensions_mut() = cx.take_request_extensions();
                        (self.guard)(__request.metadata()).map_err(|status| {
                            cx.merge_response_headers(status.metadata().clone().into_headers());
                            Self::#convert_status(status)
                        })?;
                        let (__metadata, __stream, _) = <T as #tonic_trait>::#fn_ident(&self.service, __request)
                            .await
                            .map_err(|status| {
                                cx.merge_response_headers(status.metadata().clone().into_headers());
                                Self::#convert_status(status)
                            })?
                            .into_parts();
                        cx.merge_response_headers(__metadata.into_headers());
                        ::core::result::Result::Ok(::std::boxed::Box::pin(
                            ::rest_over_grpc::codegen_helpers::map_stream_status(
                                __stream,
                                Self::#convert_stream_status as fn(::tonic::Status) -> ::rest_over_grpc::handling::Status,
                            ),
                        ))
                    }
                };
            }

            quote! {
                async fn #fn_ident(
                    &self,
                    request: #req_ty,
                    cx: &mut ::rest_over_grpc::handling::Context,
                ) -> ::core::result::Result<#resp_ty, ::rest_over_grpc::handling::Status> {
                    let mut __request = ::tonic::Request::new(request);
                    *__request.metadata_mut() =
                        ::tonic::metadata::MetadataMap::from_headers(cx.take_request_headers());
                    *__request.extensions_mut() = cx.take_request_extensions();
                    (self.guard)(__request.metadata()).map_err(|status| {
                        cx.merge_response_headers(status.metadata().clone().into_headers());
                        Self::#convert_status(status)
                    })?;
                    match <T as #tonic_trait>::#fn_ident(&self.service, __request).await {
                        ::core::result::Result::Ok(response) => {
                            let (__metadata, __message, _) = response.into_parts();
                            cx.merge_response_headers(__metadata.into_headers());
                            ::core::result::Result::Ok(__message)
                        }
                        ::core::result::Result::Err(status) => {
                            cx.merge_response_headers(status.metadata().clone().into_headers());
                            ::core::result::Result::Err(Self::#convert_status(status))
                        }
                    }
                }
            }
        });

        let (bridge_module_name, bridge_struct_name) = bridge_names(&self.trait_name);
        let bridge = ident(&bridge_struct_name);
        let bridge_module = ident(&bridge_module_name);
        let doc = format!(
            " Adapts `tonic`'s `{0}` server trait to REST. Tonic transport interceptors\n are not invoked: construct with `with_guard` or deliberately acknowledge external\n authorization with `externally_authenticated`. Route matching and bounded request\n decoding happen before the guard, so malformed requests can return `400` without\n invoking it.",
            self.trait_name
        );
        quote! {
            #[allow(non_snake_case, reason = "preserve the service name to keep bridge namespaces distinct")]
            pub mod #bridge_module {
            #[allow(unused_imports, reason = "generated types may refer to sibling protobuf types")]
            use super::*;

            #[doc = #doc]
            #[derive(Clone)]
            pub struct #bridge<T, G> {
                service: T,
                guard: G,
            }

            impl<T, G> ::core::fmt::Debug for #bridge<T, G> {
                fn fmt(&self, formatter: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result {
                    formatter.debug_struct(::core::stringify!(#bridge)).finish_non_exhaustive()
                }
            }

            impl<T, G> #bridge<T, G>
            where
                G: ::core::ops::Fn(&::tonic::metadata::MetadataMap)
                    -> ::core::result::Result<(), ::tonic::Status>,
            {
                /// Checks REST request metadata after route matching and bounded
                /// request decoding, but before invoking any tonic handler.
                ///
                /// A malformed request can therefore return `400 Bad Request`
                /// without invoking the guard.
                pub fn with_guard(service: T, guard: G) -> Self {
                    Self { service, guard }
                }

                #[allow(dead_code, reason = "empty service definitions have no bridged RPCs")]
                fn #convert_status(status: ::tonic::Status) -> ::rest_over_grpc::handling::Status {
                    let mut converted = ::rest_over_grpc::handling::Status::new(
                        ::rest_over_grpc::handling::Code::from_i32(status.code() as i32)
                            .unwrap_or(::rest_over_grpc::handling::Code::Unknown),
                        status.message(),
                    );
                    if !status.details().is_empty() {
                        converted = converted.with_detail(
                            ::rest_over_grpc::codegen_helpers::grpc_status_details(status.details())
                        );
                    }
                    converted
                }

                #[allow(dead_code, reason = "services without streaming RPCs do not use this converter")]
                fn #convert_stream_status(status: ::tonic::Status) -> ::rest_over_grpc::handling::Status {
                    // Stream item errors occur after response headers are committed.
                    // Carry their metadata losslessly in the error detail instead.
                    let metadata = status.metadata().clone();
                    let mut converted = Self::#convert_status(status);
                    if !metadata.is_empty() {
                        converted = converted.with_details(metadata.iter().map(|entry| {
                            match entry {
                                ::tonic::metadata::KeyAndValueRef::Ascii(key, value) => {
                                    match value.to_str() {
                                        ::core::result::Result::Ok(text) => {
                                            ::rest_over_grpc::codegen_helpers::grpc_ascii_metadata(
                                                key.as_str(),
                                                text,
                                            )
                                        }
                                        ::core::result::Result::Err(_) => {
                                            ::rest_over_grpc::codegen_helpers::grpc_opaque_metadata(
                                                key.as_str(),
                                                value.as_encoded_bytes(),
                                            )
                                        }
                                    }
                                }
                                ::tonic::metadata::KeyAndValueRef::Binary(key, value) => {
                                    match value.to_bytes() {
                                        ::core::result::Result::Ok(bytes) => {
                                            ::rest_over_grpc::codegen_helpers::grpc_binary_metadata(
                                                key.as_str(),
                                                bytes.as_ref(),
                                            )
                                        }
                                        ::core::result::Result::Err(_) => {
                                            ::rest_over_grpc::codegen_helpers::grpc_opaque_metadata(
                                                key.as_str(),
                                                value.as_encoded_bytes(),
                                            )
                                        }
                                    }
                                }
                            }
                        }));
                    }
                    converted
                }
            }

            impl<T> #bridge<T, fn(&::tonic::metadata::MetadataMap) -> ::core::result::Result<(), ::tonic::Status>> {
                /// Acknowledges that authorization is enforced outside this bridge,
                /// before requests reach the transcoder. Tonic interceptors do not run.
                pub fn externally_authenticated(service: T) -> Self {
                    fn acknowledged(_: &::tonic::metadata::MetadataMap)
                        -> ::core::result::Result<(), ::tonic::Status> {
                        ::core::result::Result::Ok(())
                    }
                    Self { service, guard: acknowledged }
                }
            }

            #[allow(
                clippy::all,
                clippy::pedantic,
                clippy::nursery,
                clippy::restriction,
                dead_code,
                unused,
                reason = "code generated by rest_over_grpc::build"
            )]
            impl<T, G> super::#our_trait for #bridge<T, G>
            where
                T: #tonic_trait,
                G: ::core::ops::Fn(&::tonic::metadata::MetadataMap)
                    -> ::core::result::Result<(), ::tonic::Status> + ::core::marker::Send + ::core::marker::Sync,
            {
                #(#arms)*
            }
            }
        }
    }

    /// Renders this definition's service trait.
    pub(crate) fn trait_code(&self) -> TokenStream {
        let trait_ident = ident(&self.trait_name);
        let send_bound = Self::send_bound();
        let supertrait = quote! { : ::core::marker::Send + ::core::marker::Sync };

        let methods = self.methods.iter().map(|m| {
            let fn_ident = ident(&to_snake_case(m.rpc()));
            let req_ty = type_path(m.request_type());
            let resp_ty = type_path(m.response_type());
            let doc_attrs = m.doc().map(|doc| {
                let lines = doc.split('\n').map(|line| quote! { #[doc = #line] });
                quote! { #(#lines)* }
            });
            let ret = if m.server_streaming() {
                quote! {
                    impl ::core::future::Future<
                        Output = ::core::result::Result<
                            ::rest_over_grpc::handling::ResponseStream<#resp_ty>,
                            ::rest_over_grpc::handling::Status,
                        >,
                    > #send_bound
                }
            } else {
                quote! {
                    impl ::core::future::Future<
                        Output = ::core::result::Result<#resp_ty, ::rest_over_grpc::handling::Status>,
                    > #send_bound
                }
            };
            quote! {
                #doc_attrs
                fn #fn_ident(&self, request: #req_ty, cx: &mut ::rest_over_grpc::handling::Context) -> #ret;
            }
        });

        let doc_attrs = self.doc.as_ref().map(|doc| {
            let lines = doc.split('\n').map(|line| quote! { #[doc = #line] });
            quote! { #(#lines)* }
        });
        quote! {
            #doc_attrs
            #[allow(
                clippy::all,
                clippy::pedantic,
                clippy::nursery,
                clippy::restriction,
                reason = "code generated by rest_over_grpc::build"
            )]
            pub trait #trait_ident #supertrait {
                #(#methods)*
            }
        }
    }

    /// The ` + Send` bound appended to generated handler return types.
    fn send_bound() -> TokenStream {
        quote! { + ::core::marker::Send }
    }
}

/// Renders the top-level `Transcoder` across all services.
pub(crate) fn generate_transcoder(services: &[ServiceDefinition], emit_tonic: bool) -> TokenStream {
    let transcoder = ident("Transcoder");
    let send_bound = ServiceDefinition::send_bound();

    let generics: Vec<Ident> = (0..services.len()).map(|i| ident(&format!("T{i}"))).collect();
    let fields = transcoder_fields(services);
    let bounds: Vec<TokenStream> = services
        .iter()
        .zip(&generics)
        .map(|(svc, g)| {
            let trait_path = qualified_type_path(&prost_identifier(&svc.trait_name), &svc.module);
            quote! { #g: #trait_path }
        })
        .collect();

    // Route tags identify the service and RPC selected by the merged router.
    let mut merged_routes: Vec<Route> = Vec::new();
    let mut decoders = Vec::new();
    let mut arms: Vec<TokenStream> = Vec::new();
    for (i, svc) in services.iter().enumerate() {
        let receiver = {
            let field = &fields[i];
            quote! { self.#field }
        };
        for method in &svc.methods {
            let base = route_name(i, method.rpc());
            let req_ty = dispatcher_type_path(&method.request_type, &svc.module);
            let (variants, routes) = assign_method_variants(&base, method, &svc.module);
            merged_routes.extend(routes);
            arms.push(transcode_arm(&variants, &receiver, &req_ty, method, &mut decoders));
        }
    }

    let resolve = generate_router_with_visibility(&merged_routes, false);
    let try_transcode_method = transcoder_try_transcode_method(&decoders, &arms, &send_bound);

    // Omit the `<…>` / `where` entirely for a service-less generator so the
    // emitted struct/impl stay valid Rust.
    let generic_params = if generics.is_empty() {
        quote! {}
    } else {
        quote! { <#(#generics),*> }
    };
    let where_clause = if bounds.is_empty() {
        quote! {}
    } else {
        quote! { where #(#bounds,)* }
    };
    let transcode_impl = transcoder_transcode_impl(&transcoder, &try_transcode_method, &generic_params, &where_clause);
    let tonic_builder = if emit_tonic {
        transcoder_tonic_builder(services)
    } else {
        quote! {}
    };

    quote! {
        #resolve

        /// Routes incoming REST requests across all generated services to the
        /// right handler. Generated by `rest_over_grpc::build`.
        #[derive(Clone)]
        #[allow(
            clippy::all,
            clippy::pedantic,
            clippy::nursery,
            clippy::restriction,
            dead_code,
            unused,
            reason = "code generated by rest_over_grpc::build"
        )]
        pub struct #transcoder #generic_params {
            #(#fields: #generics,)*
        }

        impl #generic_params ::core::fmt::Debug for #transcoder #generic_params {
            fn fmt(&self, f: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result {
                f.debug_struct(::core::stringify!(#transcoder)).finish_non_exhaustive()
            }
        }

        #[allow(
            clippy::all,
            clippy::pedantic,
            clippy::nursery,
            clippy::restriction,
            dead_code,
            unused,
            reason = "code generated by rest_over_grpc::build"
        )]
        impl #generic_params #transcoder #generic_params #where_clause {
            /// Creates a transcoder owning the given service handlers.
            pub fn new(#(#fields: #generics,)*) -> Self {
                Self { #(#fields,)* }
            }
        }

        #transcode_impl
        #tonic_builder
    }
}

/// Emits `Transcoder::from_tonic(...)`, the unarmed `TonicTranscoderBuilder`
/// struct, and its [`TranscodeBuilder`] impl when `tonic` bridge emission is
/// enabled.
///
/// For a single service, `from_tonic` accepts `H0` directly; for multiple
/// services, it accepts the tuple `(H0, H1, ...)`. `TonicTranscoderBuilder`
/// intentionally does not implement [`Transcode`], forcing callers to choose
/// either `.with_guard(...)` or `.externally_authenticated()`.
#[expect(
    clippy::too_many_lines,
    reason = "emits the cohesive unarmed builder struct, from_tonic entry point, inherent methods, and TranscodeBuilder impl"
)]
fn transcoder_tonic_builder(services: &[ServiceDefinition]) -> TokenStream {
    if services.is_empty() {
        return quote! {};
    }

    let handler_generics: Vec<Ident> = (0..services.len()).map(|i| ident(&format!("H{i}"))).collect();
    let handler_fields: Vec<Ident> = (0..services.len()).map(|i| ident(&format!("h{i}"))).collect();

    let mut ext_auth_bridge_types = Vec::with_capacity(services.len());
    let mut guarded_bridge_types = Vec::with_capacity(services.len());
    let mut bounds = Vec::with_capacity(services.len());
    let mut ext_auth_ctor_args = Vec::with_capacity(services.len());
    let mut guarded_ctor_args = Vec::with_capacity(services.len());

    let last = services.len() - 1;
    for (i, svc) in services.iter().enumerate() {
        let h_ty = &handler_generics[i];
        let h_field = &handler_fields[i];
        let (bridge_module_name, bridge_struct_name) = bridge_names(&svc.trait_name);
        let bridge_path = qualified_type_path(&format!("{bridge_module_name}::{bridge_struct_name}"), &svc.module);
        let tonic_trait_name = prost_type_identifier(&svc.trait_name);
        let tonic_module = tonic_snake_case(&tonic_trait_name);
        let tonic_trait = qualified_type_path(&format!("{tonic_module}_server::{tonic_trait_name}"), &svc.module);

        ext_auth_bridge_types.push(quote! {
            #bridge_path<
                #h_ty,
                fn(&::tonic::metadata::MetadataMap) -> ::core::result::Result<(), ::tonic::Status>,
            >
        });
        guarded_bridge_types.push(quote! { #bridge_path<#h_ty, G> });
        bounds.push(quote! { #h_ty: #tonic_trait });
        ext_auth_ctor_args.push(quote! { #bridge_path::externally_authenticated(self.#h_field) });
        let guard_expr = if i < last {
            quote! { ::core::clone::Clone::clone(&guard) }
        } else {
            quote! { guard }
        };
        guarded_ctor_args.push(quote! { #bridge_path::with_guard(self.#h_field, #guard_expr) });
    }

    let (handlers_ty, handlers_pat) = if services.len() == 1 {
        let h_ty = &handler_generics[0];
        let h_field = &handler_fields[0];
        (quote! { #h_ty }, quote! { #h_field })
    } else {
        (quote! { (#(#handler_generics,)*) }, quote! { (#(#handler_fields,)*) })
    };

    let guard_clone_bound = if services.len() > 1 {
        quote! { + ::core::clone::Clone }
    } else {
        quote! {}
    };

    let from_tonic_doc_lines: Vec<String> = if services.len() == 1 {
        vec![
            format!(
                " Starts building a [`Transcoder`] around a `tonic` `{}` service implementation.",
                services[0].trait_name
            ),
            String::new(),
            format!(" Pass the handler for `{}` directly.", services[0].trait_name),
            String::new(),
            " Call [`TonicTranscoderBuilder::with_guard`] or".to_owned(),
            " [`TonicTranscoderBuilder::externally_authenticated`] (or pass".to_owned(),
            " the returned builder to a [`TranscodeBuilder`](::rest_over_grpc::transcoding::TranscodeBuilder)".to_owned(),
            " consumer) to arm the transcoder.".to_owned(),
        ]
    } else {
        let mut lines = vec![
            " Starts building a [`Transcoder`] around `tonic` service implementations.".to_owned(),
            String::new(),
            " Pass a tuple of handlers in the same service order as [`Transcoder::new`]:".to_owned(),
            String::new(),
        ];
        for (i, svc) in services.iter().enumerate() {
            lines.push(format!(" - `{i}`: `{}`", svc.trait_name));
        }
        lines.extend([
            String::new(),
            " Call [`TonicTranscoderBuilder::with_guard`] or".to_owned(),
            " [`TonicTranscoderBuilder::externally_authenticated`] (or pass".to_owned(),
            " the returned builder to a [`TranscodeBuilder`](::rest_over_grpc::transcoding::TranscodeBuilder)".to_owned(),
            " consumer) to arm the transcoder.".to_owned(),
        ]);
        lines
    };

    let with_guard_ownership_doc_lines: Vec<&str> = if services.len() == 1 {
        vec![" Moves `guard` directly into the generated service bridge."]
    } else {
        vec![
            " Each generated service bridge owns a guard: `guard` is cloned for",
            " all but the last bridge and moved into the last, so `G` must",
            " implement [`Clone`](::core::clone::Clone). Whether bridges share",
            " underlying state depends on `G`'s `Clone` implementation.",
        ]
    };

    quote! {
        /// Unarmed builder returned by [`Transcoder::from_tonic`].
        ///
        /// Does not implement [`Transcode`](::rest_over_grpc::transcoding::Transcode)
        /// until armed with [`with_guard`](Self::with_guard) or
        /// [`externally_authenticated`](Self::externally_authenticated) (or via
        /// [`TranscodeBuilder`](::rest_over_grpc::transcoding::TranscodeBuilder)).
        #[derive(Clone)]
        #[allow(
            clippy::all,
            clippy::pedantic,
            clippy::nursery,
            clippy::restriction,
            dead_code,
            unused,
            missing_debug_implementations,
            reason = "code generated by rest_over_grpc::build"
        )]
        pub struct TonicTranscoderBuilder<#(#handler_generics),*> {
            #(#handler_fields: #handler_generics,)*
        }

        #[allow(
            clippy::all,
            clippy::pedantic,
            clippy::nursery,
            clippy::restriction,
            dead_code,
            unused,
            reason = "code generated by rest_over_grpc::build"
        )]
        impl<#(#handler_generics),*> Transcoder<#(#ext_auth_bridge_types),*>
        where
            #(#bounds,)*
        {
            #(#[doc = #from_tonic_doc_lines])*
            #[must_use]
            pub fn from_tonic(#handlers_pat: #handlers_ty) -> TonicTranscoderBuilder<#(#handler_generics),*> {
                TonicTranscoderBuilder { #(#handler_fields),* }
            }
        }

        #[allow(
            clippy::all,
            clippy::pedantic,
            clippy::nursery,
            clippy::restriction,
            dead_code,
            unused,
            reason = "code generated by rest_over_grpc::build"
        )]
        impl<#(#handler_generics),*> TonicTranscoderBuilder<#(#handler_generics),*>
        where
            #(#bounds,)*
        {
            /// Arms this builder with an explicit REST authorization guard that
            /// checks request metadata before invoking any `tonic` handler.
            ///
            #(#[doc = #with_guard_ownership_doc_lines])*
            #[must_use]
            pub fn with_guard<G>(self, guard: G) -> Transcoder<#(#guarded_bridge_types),*>
            where
                G: ::core::ops::Fn(&::tonic::metadata::MetadataMap) -> ::core::result::Result<(), ::tonic::Status>
                    #guard_clone_bound
                    + ::core::marker::Send
                    + ::core::marker::Sync,
            {
                Transcoder::new(#(#guarded_ctor_args),*)
            }

            /// Arms this builder by acknowledging that authorization is
            /// enforced externally before requests reach the transcoder.
            ///
            /// Tonic transport interceptors do not run on REST calls. Only call
            /// this when an upstream REST layer enforces equivalent
            /// authentication and authorization before requests reach the
            /// transcoder. See
            /// [`TranscodeBuilder::externally_authenticated`](::rest_over_grpc::transcoding::TranscodeBuilder::externally_authenticated).
            #[must_use]
            pub fn externally_authenticated(self) -> Transcoder<#(#ext_auth_bridge_types),*> {
                Transcoder::new(#(#ext_auth_ctor_args),*)
            }
        }

        #[allow(
            clippy::all,
            clippy::pedantic,
            clippy::nursery,
            clippy::restriction,
            dead_code,
            unused,
            reason = "code generated by rest_over_grpc::build"
        )]
        impl<#(#handler_generics),*> ::rest_over_grpc::transcoding::TranscodeBuilder
            for TonicTranscoderBuilder<#(#handler_generics),*>
        where
            #(#bounds,)*
        {
            type Output = Transcoder<#(#ext_auth_bridge_types),*>;

            fn externally_authenticated(self) -> Self::Output {
                Self::externally_authenticated(self)
            }
        }
    }
}

/// Returns the generated `(module_name, struct_name)` pair for a service's
/// tonic REST bridge so the declaration and `from_tonic` builder share one
/// naming rule.
fn bridge_names(trait_name: &str) -> (String, String) {
    (format!("__rest_over_grpc_bridge_{trait_name}"), format!("{trait_name}RestBridge"))
}

/// The generated `Transcoder`'s
/// [`Transcode`](::rest_over_grpc::transcoding::Transcode) impl
/// (`try_transcode`, `try_transcode_with_extensions`, and
/// `transcode_with_extensions`, with legacy `transcode` defaulted).
///
/// `transcode_with_extensions` is overridden explicitly because the trait's
/// default implementation discards extensions and delegates to `transcode` to
/// preserve custom legacy overrides, whereas the HTTP adapter calls
/// `transcode_with_extensions` and needs generated transcoders to forward the
/// extension map to `try_transcode_with_extensions`.
fn transcoder_transcode_impl(
    transcoder: &Ident,
    try_transcode_method: &TokenStream,
    generic_params: &TokenStream,
    where_clause: &TokenStream,
) -> TokenStream {
    quote! {
        #[allow(
            clippy::all,
            clippy::pedantic,
            clippy::nursery,
            clippy::restriction,
            dead_code,
            unused,
            reason = "code generated by rest_over_grpc::build"
        )]
        impl #generic_params ::rest_over_grpc::transcoding::Transcode for #transcoder #generic_params #where_clause {
            #try_transcode_method
        }
    }
}

/// The `try_transcode`, `try_transcode_with_extensions`, and
/// `transcode_with_extensions` method bodies for the generated `Transcoder`'s
/// [`Transcode`](::rest_over_grpc::transcoding::Transcode) impl. It calls the
/// module-level `resolve` router emitted alongside it and yields a
/// [`TranscodeResponse`](::rest_over_grpc::transcoding::TranscodeResponse) so a
/// single transcode call serves both unary and server-streaming RPCs.
/// `transcode` is a default trait method.
fn transcoder_try_transcode_method(decoders: &[TokenStream], arms: &[TokenStream], send_bound: &TokenStream) -> TokenStream {
    let transcode_with_extensions_method = transcoder_transcode_with_extensions_method(send_bound);
    quote! {
        /// Transcodes an HTTP request to the matching service, returning
        /// [`None`](::core::option::Option::None) if no route matches the method
        /// and path.
        ///
        /// Yields a
        /// [`TranscodeResponse`](::rest_over_grpc::transcoding::TranscodeResponse): a
        /// unary RPC's buffered response, or a server-streaming RPC's live frame
        /// stream. Generated by `rest_over_grpc::build`.
        #[allow(
            clippy::all,
            clippy::pedantic,
            clippy::nursery,
            clippy::restriction,
            dead_code,
            unused,
            reason = "code generated by rest_over_grpc::build"
        )]
        fn try_transcode(
            &self,
            method: &str,
            target: &str,
            headers: ::rest_over_grpc::codegen_helpers::HeaderMap,
            body: &[u8],
        ) -> impl ::core::future::Future<Output = ::core::option::Option<::rest_over_grpc::transcoding::TranscodeResponse>> #send_bound {
            self.try_transcode_with_extensions(
                method,
                target,
                headers,
                ::rest_over_grpc::codegen_helpers::Extensions::new(),
                body,
            )
        }

        #[allow(
            clippy::all,
            clippy::pedantic,
            clippy::nursery,
            clippy::restriction,
            dead_code,
            unused,
            reason = "code generated by rest_over_grpc::build"
        )]
        fn try_transcode_with_extensions(
            &self,
            method: &str,
            target: &str,
            headers: ::rest_over_grpc::codegen_helpers::HeaderMap,
            extensions: ::rest_over_grpc::codegen_helpers::Extensions,
            body: &[u8],
        ) -> impl ::core::future::Future<Output = ::core::option::Option<::rest_over_grpc::transcoding::TranscodeResponse>> #send_bound {
            #(#decoders)*

            async move {
                let (path, query) = ::rest_over_grpc::codegen_helpers::split_query(target);

                let matched = match Route::resolve(method, path) {
                    ::core::option::Option::Some(matched) => matched,
                    ::core::option::Option::None => {
                        return ::core::option::Option::None;
                    }
                };

                let query_pairs = match ::rest_over_grpc::codegen_helpers::QueryPairs::parse_limited(query.unwrap_or("")) {
                    ::core::result::Result::Ok(pairs) => pairs,
                    ::core::result::Result::Err(error) => {
                        let status = error.into_status();
                        return ::core::option::Option::Some(
                            ::rest_over_grpc::transcoding::TranscodeResponse::Unary(
                                ::rest_over_grpc::transcoding::HttpResponse::from_status(&status),
                            ),
                        );
                    }
                };

                let mut cx = ::rest_over_grpc::handling::Context::new(headers).with_request_extensions(extensions);

                let mut response: ::rest_over_grpc::transcoding::TranscodeResponse = match matched {
                    #(#arms)*
                    #[allow(unreachable_patterns, reason = "the route enum match is exhaustive; this is a defensive fallback")]
                    _ => return ::core::option::Option::None,
                };

                let __response_headers = cx.into_response_headers();
                match &mut response {
                    ::rest_over_grpc::transcoding::TranscodeResponse::Unary(__unary) => {
                        __unary.merge_headers(__response_headers);
                    }
                    ::rest_over_grpc::transcoding::TranscodeResponse::Streaming(__streaming) => {
                        __streaming.merge_headers(__response_headers);
                    }
                }
                ::core::option::Option::Some(response)
            }
        }

        #transcode_with_extensions_method
    }
}

/// The `transcode_with_extensions` method body for the generated `Transcoder`'s
/// [`Transcode`](::rest_over_grpc::transcoding::Transcode) impl.
fn transcoder_transcode_with_extensions_method(send_bound: &TokenStream) -> TokenStream {
    quote! {
        #[allow(
            clippy::all,
            clippy::pedantic,
            clippy::nursery,
            clippy::restriction,
            dead_code,
            unused,
            reason = "code generated by rest_over_grpc::build"
        )]
        fn transcode_with_extensions(
            &self,
            method: &str,
            target: &str,
            headers: ::rest_over_grpc::codegen_helpers::HeaderMap,
            extensions: ::rest_over_grpc::codegen_helpers::Extensions,
            body: &[u8],
        ) -> impl ::core::future::Future<Output = ::rest_over_grpc::transcoding::TranscodeResponse> #send_bound {
            async move {
                self.try_transcode_with_extensions(method, target, headers, extensions, body)
                    .await
                    .unwrap_or_else(|| {
                        ::rest_over_grpc::transcoding::TranscodeResponse::Unary(
                            ::rest_over_grpc::transcoding::HttpResponse::not_found(),
                        )
                    })
            }
        }
    }
}

/// Keep natural names for unique services and use a distinct suffix namespace for duplicates.
fn transcoder_fields(services: &[ServiceDefinition]) -> Vec<Ident> {
    let mut seen = HashSet::new();
    let mut duplicates = HashSet::new();
    let names: Vec<_> = services.iter().map(|service| to_snake_case(service.trait_name())).collect();
    for name in &names {
        if !seen.insert(name) {
            duplicates.insert(name);
        }
    }
    names
        .iter()
        .enumerate()
        .map(|(index, name)| {
            if !duplicates.contains(name) {
                return ident(name);
            }
            // Natural snake-case names never end in a digit followed by an underscore.
            ident(&format!("{name}_{index}_"))
        })
        .collect()
}

/// A globally-unique transcode name for the `rpc` of the service at `index`, used
/// as the router leaf key and the route enum variant so routing resolves
/// directly to `(service, rpc)`. Suffixing the RPC with the service index keeps
/// it a valid, collision-free Rust identifier even when two services share an
/// RPC name.
fn route_name(index: usize, rpc: &str) -> String {
    format!("{rpc}_{index}")
}

/// One route enum variant a transcode arm keys on: its name (see [`route_name`])
/// and its capture signature — the ordered dotted field paths of the path
/// variables it captures (empty for a unit variant). The signature drives both
/// the destructuring pattern and the field pokes the arm emits. `enum_types` is
/// aligned with `signature`: it holds the (module-qualified) generated Rust enum
/// type for each capture that targets a proto `enum` field, and `None` for every
/// other capture (handled by type inference through `parse_path_field`).
struct RouteVariant {
    name: String,
    signature: Vec<Vec<String>>,
    enum_types: Vec<Option<TokenStream>>,
    reserved_expansions: Vec<bool>,
    body: RequestBody,
    response_body: ResponseBody,
    response_body_default: Option<String>,
}

/// The ordered capture signature of a path template and whether each capture is
/// a multi-segment reserved expansion.
fn capture_signature(template: &PathTemplate<'_>) -> (Vec<Vec<String>>, Vec<bool>) {
    let mut paths = Vec::new();
    let mut reserved = Vec::new();
    for segment in template.segments() {
        match segment {
            Segment::Variable(variable) => {
                let segments = variable.segments();
                // #[gamma::skip(iter.any_to_all, reason = "The unchanged left alternative handles every non-singleton; any and all are identical for the remaining exactly-one-segment case")]
                let is_reserved = segments.len() != 1 || segments.clone().any(|segment| matches!(segment, Segment::Rest));
                paths.push(variable.field_path().split('.').map(str::to_owned).collect());
                reserved.push(is_reserved);
            }
            Segment::Affix { name, .. } => {
                paths.push(name.split('.').map(str::to_owned).collect());
                reserved.push(false);
            }
            _ => {}
        }
    }
    (paths, reserved)
}

/// Assigns a distinct generated route variant to every HTTP binding.
///
/// Bindings cannot share a variant solely because their capture fields match:
/// each binding has independent request- and response-body mappings that the
/// transcode arm must preserve.
fn assign_method_variants(base: &str, method: &ServiceMethod, module: &str) -> (Vec<RouteVariant>, Vec<Route>) {
    let mut variants = Vec::new();
    let mut routes = Vec::new();
    for (index, route) in method.routes().iter().enumerate() {
        let name = if index == 0 { base.to_owned() } else { format!("{base}_b{index}") };
        let (signature, reserved_expansions) = capture_signature(&route.template());
        let enum_types = signature.iter().map(|path| enum_type_for(method, path, module)).collect();
        variants.push(RouteVariant {
            name: name.clone(),
            signature,
            enum_types,
            reserved_expansions,
            body: route.body().clone(),
            response_body: route.response_body().clone(),
            response_body_default: method.response_body_defaults().get(index).cloned().flatten(),
        });
        routes.push(rename_route(route, &name));
    }
    (variants, routes)
}

/// The module-qualified generated Rust enum type for the capture at `path`, or
/// `None` if that capture does not target a proto `enum` field. Only package-relative
/// paths need to move from the service module into the transcoder's scope.
fn enum_type_for(method: &ServiceMethod, path: &[String], module: &str) -> Option<TokenStream> {
    method
        .enum_fields()
        .iter()
        .find(|(field_path, _)| field_path.as_slice() == path)
        .map(|(_, enum_type)| dispatcher_type_path(enum_type, module))
}

fn dispatcher_type_path(path: &ScopedTypePath, module: &str) -> TokenStream {
    match path {
        ScopedTypePath::Service(path) => qualified_type_path(path, module),
        ScopedTypePath::Transcoder(path) => type_path(path),
    }
}

/// The `Route` enum field identifier for a captured path variable, built from
/// [`routerama_build::route_field_name`] — the single source of truth for the
/// generated field-naming scheme — so patterns bind exactly the names `resolve`
/// fills in. `path` is the capture's (possibly dotted) name segments, rejoined
/// into the dotted name the mapping expects.
fn capture_field_ident(path: &[String]) -> Ident {
    Ident::new(&routerama_build::route_field_name(path.join(".")), Span::call_site())
}

/// The transcoder-local binding a route variant's captured path variable is
/// destructured into, by capture position. A reserved `__cap{n}` name so it can
/// never collide with the transcoder's own locals (`request`, `body`, `cx`,
/// `query_pairs`, …) even when a proto field bound in the path is named after
/// one of them — the captured field name only appears on the left of the pattern
/// (`field: __capN`), never as the binding referenced by the pokes.
fn capture_binding_ident(index: usize) -> Ident {
    Ident::new(&format!("__cap{index}"), Span::call_site())
}

/// The destructuring `match` pattern for one route variant: `Route::Name { .. }`
/// binding each captured path variable to a reserved `__cap{n}` local (keyed by
/// [`capture_binding_ident`]), or a unit `Route::Name` for a capture-less route.
/// `Route` is the enum emitted by the router codegen alongside `resolve`; the
/// field names come from [`capture_field_ident`], so the pattern reads exactly
/// the names `resolve` fills in while the bindings stay collision-free.
fn variant_pattern(variant: &RouteVariant) -> TokenStream {
    let ident = Ident::new(&variant.name, Span::call_site());
    if variant.signature.is_empty() {
        quote! { Route::#ident }
    } else {
        let fields = variant.signature.iter().enumerate().map(|(index, path)| {
            let field = capture_field_ident(path);
            let binding = capture_binding_ident(index);
            quote! { #field: #binding }
        });
        quote! { Route::#ident { #(#fields),* } }
    }
}

/// The message field-access identifier for one dotted-path segment, matching
/// `prost`'s snake-casing and reserved-word handling.
fn field_segment_ident(segment: &str) -> Ident {
    ident(&prost_snake_identifier(segment))
}

/// The statements that poke a route variant's captured path variables directly
/// into the decoded request message `request`, one per capture. Each reads the
/// destructured `&str` from the matched variant and assigns it into the message
/// field the capture targets — for a dotted path (`shelf.id`) the non-leaf
/// segments are materialized with `get_or_insert_with(Default::default)` (which
/// works whether `prost` wrapped the nested message in `Option<_>` or
/// `Option<Box<_>>`). A scalar/`bytes`/`optional` leaf is parsed via
/// [`parse_path_field`](rest_over_grpc::codegen_helpers::parse_path_field), whose
/// target type is inferred from the field. An `enum` leaf — a bare `i32`, so not
/// distinguishable by type — is parsed via
/// [`parse_path_enum_value`](rest_over_grpc::codegen_helpers::parse_path_enum_value)
/// with the field's concrete enum type (from `variant.enum_types`), so the value
/// can be given by name or number; the resulting `i32` is `.into()`-ed to fit
/// either a plain `i32` or an `optional` enum's `Option<i32>` field. Path
/// variables take highest precedence, so these run after the body/query decode.
/// `set_status` maps a parse failure to a status error via `?`.
fn variant_pokes(variant: &RouteVariant) -> TokenStream {
    let statements = variant
        .signature
        .iter()
        .zip(&variant.enum_types)
        .zip(&variant.reserved_expansions)
        .enumerate()
        .map(|(capture_index, ((path, enum_type), reserved))| {
            let capture = capture_binding_ident(capture_index);
            // Materialize intermediate message fields before assigning the leaf.
            let mut lvalue = quote! { request };
            for (index, segment) in path.iter().enumerate() {
                let seg = field_segment_ident(segment);
                if index + 1 < path.len() {
                    lvalue = quote! { #lvalue.#seg.get_or_insert_with(::core::default::Default::default) };
                } else {
                    lvalue = quote! { #lvalue.#seg };
                }
            }
            if let Some(enum_type) = enum_type {
                let parser = if *reserved {
                    quote! { parse_reserved_path_enum_value }
                } else {
                    quote! { parse_path_enum_value }
                };
                quote! {
                    #lvalue = ::rest_over_grpc::codegen_helpers::#parser(#capture, #enum_type::from_str_name)
                        .map_err(::rest_over_grpc::codegen_helpers::TranscodeError::into_status)?
                        .into();
                }
            } else {
                let parser = if *reserved {
                    quote! { parse_reserved_path_field }
                } else {
                    quote! { parse_path_field }
                };
                quote! {
                    #lvalue = ::rest_over_grpc::codegen_helpers::#parser(#capture)
                        .map_err(::rest_over_grpc::codegen_helpers::TranscodeError::into_status)?;
                }
            }
        });
    quote! { #(#statements)* }
}

/// Clones `route` with its RPC replaced by the transcode `name`.
fn rename_route(route: &Route, name: &str) -> Route {
    Route::new(
        name.to_owned(),
        route.method().clone(),
        route.pattern().to_owned(),
        route.body().clone(),
        route.response_body().clone(),
    )
}

pub(super) fn rust_module_segments(module: &str) -> impl Iterator<Item = String> {
    module.split_terminator('.').map(prost_snake_identifier)
}

/// Qualifies a generated type/trait path for use from the transcoder's scope
/// (which sits outside the per-package service modules).
///
/// A rooted path (`::`, `crate`, `$crate`) — an extern override or a
/// manual crate-relative path — is already absolute and used as-is. Otherwise
/// the path is package-relative (as produced by `relative_type_path`): it is
/// resolved into an absolute path by consuming each leading `super::` against a
/// segment of the service's `module` (proto package, dotted → `::`) and
/// prefixing the remaining package segments. This yields the correct path for
/// same-package, nested, sub-package, parent, and sibling-package types alike.
fn qualified_type_path(path: &str, module: &str) -> TokenStream {
    if module.is_empty() {
        // In the same scope, `self::T0` must not bind to the dispatcher's generic `T0`.
        return type_path(path);
    }
    let segments = rust_module_segments(module).map(|segment| type_path(&segment)).collect();
    resolve_type_path(path, Some(segments))
}

/// `Some(package)` supplies the service module segments for dispatcher emission.
/// `None` emits from a bridge one module below the service, so relative paths
/// need an extra `super::`.
fn resolve_type_path(path: &str, mut package: Option<Vec<TokenStream>>) -> TokenStream {
    let tokens = type_path(path);
    let mut rest = tokens.clone().into_iter().peekable();
    match rest.peek() {
        Some(TokenTree::Ident(root)) if root == "crate" => return tokens,
        Some(TokenTree::Ident(_)) => {}
        _ => return tokens,
    }
    while let Some(TokenTree::Ident(root)) = rest.peek() {
        match root.to_string().as_str() {
            "self" => {}
            "super" if package.as_mut().and_then(Vec::pop).is_some() => {}
            "super" if package.is_some() => return rest.collect(),
            // #[gamma::skip(loop.break_to_continue, tag = "timeout", reason = "Continuing without consuming the non-qualifier revisits the same token forever")]
            _ => break,
        }
        // Consume the qualifier and both colons, independent of source whitespace.
        let second_colon = rest.nth(2);
        if second_colon.is_none() {
            return tokens;
        }
    }
    let rest: TokenStream = rest.collect();
    match package {
        // At dispatcher scope, an unqualified name can resolve to a handler generic.
        Some(prefix) if prefix.is_empty() => quote! { self :: #rest },
        Some(prefix) => quote! { #(#prefix ::)* #rest },
        None => quote! { super :: #rest },
    }
}

/// The `let __stream_encoding = …;` binding for a server-streaming arm. It
/// negotiates the encoding from all of the request `Context`'s `Accept` headers, so only
/// a matched streaming route pays the lookup (unary routes skip it entirely).
fn stream_encoding_binding() -> TokenStream {
    quote! {
        let __stream_encoding = ::rest_over_grpc::codegen_helpers::StreamEncoding::from_accept_values(
            cx.request_headers().get_all("accept").iter().filter_map(|value| value.to_str().ok()),
        );
    }
}

// Serde does not distinguish map visitors from custom message visitors, or
// enum names from numbers in deserialize_any. Supply both from the descriptor.
fn query_lookups(table: &QueryFields) -> TokenStream {
    let json_name = if table.aliases.is_empty() {
        quote! { |_, field| field }
    } else {
        let aliases = table.aliases.iter().map(|(id, name, json)| quote! { (#id, #name) => #json, });
        quote! {
            |message, field| match (message, field) {
                #(#aliases)*
                _ => field,
            }
        }
    };
    let children = table.messages.iter().map(|row| {
        let source = row.source;
        let (child, is_map) = row.target();
        let field = match &row.kind {
            QueryTransitionKind::NamedMessage(name) | QueryTransitionKind::NamedMap(name) => quote! { #name },
            QueryTransitionKind::MapKeyToMessage => quote! { _ },
        };
        quote! { (#source, #field) => ::core::option::Option::Some((#child, #is_map)), }
    });
    // The overlay builds ordinary dotted objects without message IDs. Transitions
    // identify map boundaries and carry IDs into nested alias and special enum lookups.
    let needs_children = table
        .messages
        .iter()
        .any(|row| matches!(row.kind, QueryTransitionKind::NamedMap(_)) || !table.values.is_empty() || !table.aliases.is_empty());
    let child_lookup = if needs_children {
        quote! {
            |message, field| match (message, field) {
                #(#children)*
                _ => ::core::option::Option::None,
            }
        }
    } else {
        quote! { |_, _| ::core::option::Option::None }
    };
    if table.values.is_empty() {
        return quote! { #json_name, #child_lookup, |_, _, _| ::core::option::Option::None };
    }
    let values = table.values.iter().map(|(id, field, name, number)| {
        let field = field.as_ref().map_or_else(|| quote! { _ }, |name| quote! { #name });
        quote! { (#id, #field, #name) => ::core::option::Option::Some(#number), }
    });
    quote! {
        #json_name, #child_lookup,
        |message, field, value| match (message, field, value) {
            #(#values)*
            _ => ::core::option::Option::None,
        }
    }
}

/// The expression that decodes the request body + query into `req_ty` and then
/// pokes this `variant`'s captured path variables into it, yielding a
/// `Result<#req_ty, Status>`. Wrapped in an immediately-invoked closure so the
/// `?` operator on the decode and each poke can early-return a status.
fn decode_and_poke(variant: &RouteVariant, req_ty: &TokenStream, decode: &TokenStream) -> TokenStream {
    let pokes = variant_pokes(variant);
    quote! {
        (|| -> ::core::result::Result<#req_ty, ::rest_over_grpc::handling::Status> {
            let mut request = #decode
                .map_err(::rest_over_grpc::codegen_helpers::TranscodeError::into_status)?;
            #pokes
            ::core::result::Result::Ok(request)
        })()
    }
}

/// Builds the `match matched` arms (one per route enum variant) for one method —
/// variants differ when `additional_bindings` capture different path variables,
/// since each carries a distinct field set and so cannot share a destructuring
/// pattern. Each arm destructures the matched variant, decodes the request
/// (body + query), and pokes the variant's captured path variables into it;
/// `receiver` is the handler field (e.g. `self.svc_0`), `req_ty` its
/// (module-qualified) request type.
///
/// Each arm evaluates to a
/// [`TranscodeResponse`](rest_over_grpc::transcoding::TranscodeResponse). A
/// server-streaming method yields a
/// [`TranscodeResponse::Streaming`](rest_over_grpc::transcoding::TranscodeResponse::Streaming)
/// on success (an initiation/decode failure stays a unary status response); a
/// unary method yields a
/// [`TranscodeResponse::Unary`](rest_over_grpc::transcoding::TranscodeResponse::Unary).
fn transcode_arm(
    variants: &[RouteVariant],
    receiver: &TokenStream,
    req_ty: &TokenStream,
    m: &ServiceMethod,
    decoders: &mut Vec<TokenStream>,
) -> TokenStream {
    let fn_ident = ident(&to_snake_case(m.rpc()));
    let lookups = m.query_fields.as_ref().map(query_lookups);
    // Bindings share the RPC's query schema, but each supplies its own body
    // mapping and applies its own captures after decoding.
    let shared = if let (Some(query), [_, _, ..]) = (&lookups, variants) {
        let name = ident(&format!("__decode_{}", decoders.len()));
        decoders.push(quote! {
            fn #name(
                pairs: &[(&str, &str)],
                body: &[u8],
                kind: ::rest_over_grpc::codegen_helpers::RequestBodyKind,
            ) -> ::core::result::Result<#req_ty, ::rest_over_grpc::codegen_helpers::TranscodeError> {
                ::rest_over_grpc::codegen_helpers::decode_request_with_fields::<#req_ty>(pairs, body, kind, #query)
            }
        });
        Some(name)
    } else {
        None
    };
    let decode = |variant: &RouteVariant| {
        let kind = body_kind_tokens(&variant.body);
        let args = quote! { query_pairs.as_slice(), body, #kind };
        let call = if let Some(name) = &shared {
            quote! { #name(#args) }
        } else if let Some(query) = &lookups {
            quote! { ::rest_over_grpc::codegen_helpers::decode_request_with_fields::<#req_ty>(#args, #query) }
        } else {
            quote! { ::rest_over_grpc::codegen_helpers::decode_request::<#req_ty>(#args) }
        };
        decode_and_poke(variant, req_ty, &call)
    };

    if m.server_streaming() {
        let stream_encoding = stream_encoding_binding();
        let arms = variants.iter().map(|variant| {
            let pattern = variant_pattern(variant);
            let response_kind = response_kind_tokens(&variant.response_body, variant.response_body_default.as_deref());
            let decoded = decode(variant);
            quote! {
                #pattern => {
                    #stream_encoding
                    match #decoded {
                        ::core::result::Result::Ok(request) => {
                            match #receiver.#fn_ident(request, &mut cx).await {
                                ::core::result::Result::Ok(stream) => {
                                    ::rest_over_grpc::transcoding::TranscodeResponse::Streaming(
                                        ::rest_over_grpc::transcoding::StreamingResponse::encode_response(
                                            stream,
                                            __stream_encoding,
                                            #response_kind,
                                        ),
                                    )
                                }
                                ::core::result::Result::Err(status) => {
                                    ::rest_over_grpc::transcoding::TranscodeResponse::Unary(
                                        ::rest_over_grpc::transcoding::HttpResponse::from_status(&status),
                                    )
                                }
                            }
                        }
                        ::core::result::Result::Err(status) => {
                            ::rest_over_grpc::transcoding::TranscodeResponse::Unary(
                                ::rest_over_grpc::transcoding::HttpResponse::from_status(&status),
                            )
                        }
                    }
                }
            }
        });
        return quote! { #(#arms)* };
    }

    let arms = variants.iter().map(|variant| {
        let pattern = variant_pattern(variant);
        let decoded = decode(variant);
        let resp_kind = response_kind_tokens(&variant.response_body, variant.response_body_default.as_deref());
        quote! {
            #pattern => {
                let result: ::core::result::Result<::std::vec::Vec<u8>, ::rest_over_grpc::handling::Status> = async {
                    let request = #decoded?;

                    let response = #receiver.#fn_ident(request, &mut cx).await?;

                    let bytes = ::rest_over_grpc::codegen_helpers::encode_response(&response, #resp_kind)
                        .map_err(::rest_over_grpc::codegen_helpers::TranscodeError::into_status)?;

                    ::core::result::Result::<::std::vec::Vec<u8>, ::rest_over_grpc::handling::Status>::Ok(bytes)
                }
                .await;

                ::rest_over_grpc::transcoding::TranscodeResponse::Unary(match result {
                    ::core::result::Result::Ok(bytes) => ::rest_over_grpc::transcoding::HttpResponse::ok_json(bytes),
                    ::core::result::Result::Err(status) => ::rest_over_grpc::transcoding::HttpResponse::from_status(&status),
                })
            }
        }
    });
    quote! { #(#arms)* }
}

fn body_kind_tokens(body: &RequestBody) -> TokenStream {
    match body {
        RequestBody::None => quote! { ::rest_over_grpc::codegen_helpers::RequestBodyKind::None },
        RequestBody::Whole => quote! { ::rest_over_grpc::codegen_helpers::RequestBodyKind::Whole },
        RequestBody::Field(field) => quote! { ::rest_over_grpc::codegen_helpers::RequestBodyKind::Field(#field) },
    }
}

fn response_kind_tokens(response_body: &ResponseBody, default: Option<&str>) -> TokenStream {
    match response_body {
        ResponseBody::Whole => quote! { ::rest_over_grpc::codegen_helpers::ResponseBodyKind::Whole },
        ResponseBody::Field(field) => {
            // pbjson omits default-valued fields, so the transcoder emits this
            // proto3-JSON default literal when the selected field is at its
            // default. `null` is a safe fallback when the default is unknown
            // (e.g. a manually built rule with no response descriptor).
            let default = default.unwrap_or("null");
            quote! { ::rest_over_grpc::codegen_helpers::ResponseBodyKind::Field { name: #field, default: #default } }
        }
    }
}

/// Builds an identifier, raw-escaping (`r#name`) any name that is a reserved
/// Rust keyword. RPC method names go through here after `snake_case`ing, so a
/// proto RPC named `Match`/`Move`/`Type`/`Loop` becomes `r#match`/`r#move`/…
/// rather than a bare `fn match` that would not compile. This mirrors what
/// `tonic-prost-build` emits for the server trait, keeping the generated REST
/// trait and its `tonic` bridge in lockstep. Non-keyword names (`PascalCase`
/// trait names, `T0` generics, `__invoke_*` helpers) are unaffected.
fn ident(name: &str) -> Ident {
    let sanitized = prost_identifier(name);
    if let Some(raw) = sanitized.strip_prefix("r#") {
        Ident::new_raw(raw, Span::call_site())
    } else {
        Ident::new(&sanitized, Span::call_site())
    }
}

/// Sanitizes a Rust identifier exactly as `prost-build` 0.14 does.
pub(crate) fn prost_identifier(name: &str) -> String {
    match name {
        "as" | "break" | "const" | "continue" | "else" | "enum" | "false" | "fn" | "for" | "if" | "impl" | "in" | "let" | "loop"
        | "match" | "mod" | "move" | "mut" | "pub" | "ref" | "return" | "static" | "struct" | "trait" | "true" | "type" | "unsafe"
        | "use" | "where" | "while" | "dyn" | "abstract" | "become" | "box" | "do" | "final" | "macro" | "override" | "priv" | "typeof"
        | "unsized" | "virtual" | "yield" | "async" | "await" | "try" | "gen" => format!("r#{name}"),
        "_" | "super" | "self" | "Self" | "extern" | "crate" => format!("{name}_"),
        value if value.starts_with(char::is_numeric) => format!("_{value}"),
        _ => name.to_owned(),
    }
}

pub(crate) fn prost_snake_identifier(name: &str) -> String {
    prost_identifier(&to_snake_case(name))
}

pub(crate) fn prost_type_identifier(name: &str) -> String {
    prost_identifier(&heck::AsUpperCamelCase(name).to_string())
}

/// Resolves a package-relative message path from inside a generated bridge
/// module nested one level below the protobuf package.
fn bridge_type_path(path: &str) -> TokenStream {
    resolve_type_path(path, None)
}

#[test]
fn bridge_paths_preserve_macro_roots_and_leading_space() {
    for (input, expected) in [
        ("  $crate::pb::Input", "$ crate :: pb :: Input"),
        ("  crate::pb::Input", "crate :: pb :: Input"),
        ("  ::external::Input", ":: external :: Input"),
        ("  self::Input", "super :: Input"),
        (" self :: Input", "super :: Input"),
        (" super :: Input", "super :: super :: Input"),
        ("  Input", "super :: Input"),
    ] {
        assert_eq!(bridge_type_path(input).to_string(), expected);
    }
}

/// Parses a fully-qualified Rust type path string into tokens, falling back to a
/// `compile_error!` invocation if the string is not a valid token sequence.
fn type_path(path: &str) -> TokenStream {
    if let Ok(tokens) = path.parse::<TokenStream>() {
        tokens
    } else {
        let message = format!("invalid type path generated for a service method: `{path}`");
        quote! { ::core::compile_error!(#message) }
    }
}

/// Converts a `PascalCase`/`camelCase` RPC name into a `snake_case` method identifier.
/// Converts a proto identifier to `snake_case`, matching the `heck`-based
/// conversion that `prost`/`tonic` use for module and field names — so
/// generated nested-type module paths and the `tonic` server-module name stay
/// consistent with them even for acronym-bearing names (e.g. `GetHTTPConfig` →
/// `get_http_config`, not `get_h_t_t_p_config`).
pub(crate) fn to_snake_case(name: &str) -> String {
    heck::AsSnakeCase(name).to_string()
}

/// Matches tonic-build's service-module naming, which inserts an underscore
/// before every uppercase letter after the first.
fn tonic_snake_case(name: &str) -> String {
    let mut snake = String::with_capacity(name.len());
    let mut chars = name.chars().peekable();
    while let Some(ch) = chars.next() {
        snake.push(ch.to_ascii_lowercase());
        if chars.peek().is_some_and(|next| next.is_uppercase()) {
            snake.push('_');
        }
    }
    snake
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "assertions match generated `{field:__capN}` destructuring patterns verbatim, not format args"
)]
mod tests {
    use http_path_template::Grammar;
    use routerama::HttpMethod;

    use super::*;
    use crate::build::Binding;
    use crate::build::generator::CodegenOptions;

    fn template(pattern: &str) -> PathTemplate<'_> {
        PathTemplate::parse(pattern, Grammar::default()).expect("valid path template")
    }

    fn rule(rpc: &str, http: HttpMethod, pattern: &str) -> HttpRule {
        HttpRule::new(rpc, http, template(pattern))
    }

    #[test]
    fn affix_signatures_keep_each_dotted_field_component() {
        let parsed = PathTemplate::parse("/prefix-{outer.inner}.suffix/{tail=**}", Grammar::default().with_segment_affixes()).unwrap();
        assert_eq!(
            capture_signature(&parsed),
            (
                vec![vec!["outer".to_owned(), "inner".to_owned()], vec!["tail".to_owned()]],
                vec![false, true]
            )
        );
    }

    #[cfg_attr(
        miri,
        ignore = "full descriptor-to-code generation and token/OpenAPI rendering exceed the Miri budget; native and cargo careful cover generation, while pure rule and binding checks run under Miri"
    )]
    #[test]
    fn captureless_variants_and_serviceless_transcoders_remain_unit_shaped() {
        let variant = RouteVariant {
            name: "Fetch".to_owned(),
            signature: vec![],
            enum_types: vec![],
            reserved_expansions: vec![],
            body: RequestBody::None,
            response_body: ResponseBody::Whole,
            response_body_default: None,
        };
        assert_eq!(variant_pattern(&variant).to_string(), "Route :: Fetch");
        let output = generate_transcoder(&[], true);
        let file = syn::parse2::<syn::File>(output).unwrap();
        let mut traits = HashSet::new();
        let mut public_new = false;
        for item in file.items {
            if let syn::Item::Impl(item) = item
                && matches!(&*item.self_ty, syn::Type::Path(path) if path.path.is_ident("Transcoder"))
            {
                assert!(item.generics.params.is_empty());
                assert!(item.generics.where_clause.is_none());
                if let Some((path, _)) = item.trait_ {
                    traits.insert(path.segments.last().unwrap().ident.to_string());
                } else {
                    public_new |= item.items.iter().any(|member| {
                        matches!(member, syn::ImplItem::Fn(method)
                            if method.sig.ident == "new"
                                && method.sig.inputs.is_empty()
                                && matches!(method.vis, syn::Visibility::Public(_)))
                    });
                }
            }
        }
        assert!(public_new);
        assert!(traits.contains("Transcode"));
        assert!(traits.contains("Debug"));
    }

    #[test]
    fn snake_case_conversion() {
        assert_eq!(to_snake_case("GetShelf"), "get_shelf");
        assert_eq!(to_snake_case("ListBooksByAuthor"), "list_books_by_author");
        assert_eq!(to_snake_case("already_snake"), "already_snake");
        assert_eq!(to_snake_case("GetHTTPConfig"), "get_http_config");
        assert_eq!(to_snake_case("MyHTTPService"), "my_http_service");
    }

    #[test]
    fn tonic_snake_case_matches_service_module_naming() {
        assert_eq!(tonic_snake_case("Greeter"), "greeter");
        assert_eq!(tonic_snake_case("ABCServiceX"), "a_b_c_service_x");
        assert_eq!(tonic_snake_case("AbcServiceX"), "abc_service_x");
        assert_eq!(tonic_snake_case("Self_"), "self_");
    }

    #[test]
    fn bridge_type_paths_are_qualified_through_the_package_module() {
        assert_eq!(bridge_type_path("Request").to_string(), "super :: Request");
        assert_eq!(
            bridge_type_path("super::other::Thing").to_string(),
            "super :: super :: other :: Thing"
        );
        assert_eq!(bridge_type_path("self::Request").to_string(), "super :: Request");
        assert_eq!(bridge_type_path("::prost_types::Empty").to_string(), ":: prost_types :: Empty");
        assert_eq!(bridge_type_path("crate::pb::Request").to_string(), "crate :: pb :: Request");
    }

    #[cfg_attr(
        miri,
        ignore = "full descriptor-to-code generation and token/OpenAPI rendering exceed the Miri budget; native and cargo careful cover generation, while pure rule and binding checks run under Miri"
    )]
    #[test]
    fn identifier_sanitization_matches_prost() {
        for (source, expected) in [
            ("gen", "r#gen"),
            ("self", "self_"),
            ("Self", "Self_"),
            ("super", "super_"),
            ("extern", "extern_"),
            ("crate", "crate_"),
            ("0field", "_0field"),
            ("ordinary", "ordinary"),
        ] {
            assert_eq!(prost_identifier(source), expected);
        }
        assert_eq!(field_segment_ident("Self").to_string(), "self_");
        assert_eq!(field_segment_ident("extern").to_string(), "extern_");
        assert_eq!(field_segment_ident("gen").to_string(), "r#gen");

        let mut generator = ServiceDefinition::new("KeywordFields", None);
        generator.add_method(
            rule("Get", HttpMethod::GET, "/v1/{gen}"),
            "crate::pb::KeywordFieldsRequest",
            "crate::pb::KeywordFieldsRequest",
            None,
        );
        let file: syn::File = syn::parse2(generator.generate(CodegenOptions::default())).expect("gen capture produces valid Rust");
        assert!(prettyplease::unparse(&file).contains("request.r#gen"));
    }

    #[test]
    fn qualified_type_path_resolves_relative_and_rooted_paths() {
        let q = |path: &str, module: &str| qualified_type_path(path, module).to_string();

        assert_eq!(q("GetShelfRequest", "library"), "library :: GetShelfRequest");
        assert_eq!(q("outer::Inner", "library"), "library :: outer :: Inner");
        assert_eq!(q("Foo", "a.b"), "a :: b :: Foo");
        assert_eq!(q("Foo", ""), "Foo");
        assert_eq!(q("super::Foo", "a.b"), "a :: Foo");
        assert_eq!(q("super::super::x::y::Foo", "a.b"), "self :: x :: y :: Foo");
        assert_eq!(q("::prost_types::Empty", "library"), ":: prost_types :: Empty");
        assert_eq!(q("crate::pb::Shelf", "library_service"), "crate :: pb :: Shelf");
        assert_eq!(q("crate", "library"), "crate");
        assert_eq!(q("self", "library"), "self");
        assert_eq!(q("self::Inner", "library"), "library :: Inner");
        assert_eq!(q("self :: Inner", "library"), "library :: Inner");
        assert_eq!(q("super :: super :: Input", "a.b.c"), "a :: Input");
        assert_eq!(q("super::super::Input", "library"), "super :: Input");
        assert!(
            !q("$crate::Macro", "library").contains("library"),
            "$crate path must pass through unprefixed"
        );
    }

    #[test]
    fn route_name_is_a_unique_identifier() {
        assert_eq!(route_name(0, "GetShelf"), "GetShelf_0");
        assert_eq!(route_name(3, "ListBooks"), "ListBooks_3");
    }

    #[cfg_attr(
        miri,
        ignore = "full descriptor-to-code generation and token/OpenAPI rendering exceed the Miri budget; native and cargo careful cover generation, while pure rule and binding checks run under Miri"
    )]
    #[test]
    fn a_service_less_transcoder_omits_generics_and_where_clause() {
        let tokens = generate_transcoder(&[], true);
        let file: syn::File = syn::parse2(tokens).expect("service-less transcoder is valid Rust");
        let pretty = prettyplease::unparse(&file);
        assert!(pretty.contains("struct Transcoder"), "{pretty}");
        let transcoder = &pretty[pretty.find("struct Transcoder").expect("transcoder struct present")..];
        assert!(!transcoder.contains("T0"), "no generic parameters: {transcoder}");
        assert!(!transcoder.contains("where"), "no where clause: {transcoder}");
    }

    #[test]
    fn transcoder_field_names_are_distinct_valid_identifiers() {
        let distinct = vec![ServiceDefinition::new("Library", None), ServiceDefinition::new("Catalog", None)];
        assert_eq!(transcoder_fields(&distinct), ["library", "catalog"]);

        let colliding = vec![ServiceDefinition::new("Library", None), ServiceDefinition::new("Library", None)];
        let fields = transcoder_fields(&colliding);
        assert_eq!(fields.len(), colliding.len());
        assert_ne!(fields[0], fields[1]);
        for field in fields {
            syn::parse2::<Ident>(quote! { #field }).unwrap();
        }
    }

    #[cfg_attr(
        miri,
        ignore = "full descriptor-to-code generation and token/OpenAPI rendering exceed the Miri budget; native and cargo careful cover generation, while pure rule and binding checks run under Miri"
    )]
    #[test]
    fn additional_bindings_with_different_captures_split_into_separate_arms() {
        let mut generator = ServiceDefinition::new("Library", None);
        generator.add_method(
            rule("GetShelf", HttpMethod::GET, "/v1/shelves/{shelf}")
                .add_binding(Binding::new(HttpMethod::GET, template("/v1/shelves/{shelf}/books/{book}"))),
            "crate::pb::GetShelfRequest",
            "crate::pb::Shelf",
            None,
        );

        let file: syn::File = syn::parse2(generator.generate(CodegenOptions::default())).expect("generated service must be valid Rust");
        let flat = prettyplease::unparse(&file).replace(' ', "");
        assert!(flat.contains("GetShelf_0{shelf:&'pstr}"), "{flat}");
        assert!(flat.contains("GetShelf_0_b1{shelf:&'pstr,book:&'pstr}"), "{flat}");
        assert!(flat.contains("Route::GetShelf_0{shelf:__cap0}=>"), "{flat}");
        assert!(flat.contains("Route::GetShelf_0_b1{shelf:__cap0,book:__cap1}=>"), "{flat}");
    }

    #[cfg_attr(
        miri,
        ignore = "full descriptor-to-code generation and token/OpenAPI rendering exceed the Miri budget; native and cargo careful cover generation, while pure rule and binding checks run under Miri"
    )]
    #[test]
    fn nested_path_variable_pokes_through_get_or_insert() {
        let mut generator = ServiceDefinition::new("Library", None);
        generator.add_method(
            rule("GetBook", HttpMethod::GET, "/v1/shelves/{shelf.id}/book"),
            "crate::pb::GetBookRequest",
            "crate::pb::Book",
            None,
        );

        let file: syn::File = syn::parse2(generator.generate(CodegenOptions::default())).expect("generated service must be valid Rust");
        let pretty = prettyplease::unparse(&file);
        let flat: String = pretty.split_whitespace().collect();
        assert!(flat.contains("Route::GetBook_0{shelf_id:__cap0}=>"), "{pretty}");
        assert!(
            flat.contains("request.shelf.get_or_insert_with(::core::default::Default::default).id=::rest_over_grpc::codegen_helpers::parse_path_field(__cap0"),
            "{pretty}"
        );
    }

    #[cfg_attr(
        miri,
        ignore = "full descriptor-to-code generation and token/OpenAPI rendering exceed the Miri budget; native and cargo careful cover generation, while pure rule and binding checks run under Miri"
    )]
    #[test]
    fn keyword_named_service_produces_valid_sanitized_rust() {
        for name in ["Self", "Loop", "Match", "Type", "Async", "Gen", "Extern", "Move"] {
            let mut generator = ServiceDefinition::new(name, None);
            generator.add_method(
                rule("Get", HttpMethod::GET, "/v1/get"),
                "crate::pb::GetRequest",
                "crate::pb::Resp",
                None,
            );
            let options = CodegenOptions { emit_tonic: true };
            let _: syn::File = syn::parse2(generator.generate(options))
                .unwrap_or_else(|error| panic!("service `{name}` must produce valid Rust: {error}"));
        }

        let mut generator = ServiceDefinition::new("Self", None);
        generator.add_method(
            rule("Get", HttpMethod::GET, "/v1/get"),
            "crate::pb::GetRequest",
            "crate::pb::Resp",
            None,
        );
        let file: syn::File = syn::parse2(generator.generate(CodegenOptions { emit_tonic: true })).expect("valid Rust");
        let pretty = prettyplease::unparse(&file);
        assert!(
            pretty.contains("trait Self_"),
            "the reserved `Self` trait must be raw-sanitized: {pretty}"
        );
        assert!(
            pretty.contains("self__server::Self_"),
            "the tonic bridge must reference the sanitized trait: {pretty}"
        );
    }

    #[cfg_attr(
        miri,
        ignore = "full descriptor-to-code generation and token/OpenAPI rendering exceed the Miri budget; native and cargo careful cover generation, while pure rule and binding checks run under Miri"
    )]
    #[test]
    fn keyword_named_rpc_emits_a_raw_identifier_method() {
        let mut generator = ServiceDefinition::new("Library", None);
        generator.add_method(
            rule("Match", HttpMethod::GET, "/v1/match"),
            "crate::pb::MatchRequest",
            "crate::pb::MatchResponse",
            None,
        );

        let file: syn::File =
            syn::parse2(generator.generate(CodegenOptions::default())).expect("keyword-named RPC must produce valid Rust");
        let pretty = prettyplease::unparse(&file);
        assert!(pretty.contains("fn r#match"), "{pretty}");
        assert!(!pretty.contains("fn match("), "keyword must be raw-escaped: {pretty}");
    }

    #[cfg_attr(
        miri,
        ignore = "full descriptor-to-code generation and token/OpenAPI rendering exceed the Miri budget; native and cargo careful cover generation, while pure rule and binding checks run under Miri"
    )]
    #[test]
    fn enum_path_variable_pokes_via_parse_path_enum_value() {
        let mut generator = ServiceDefinition::new("Library", None);
        generator.add_method(
            rule("ListByState", HttpMethod::GET, "/v1/books/state/{state}").path_field_enum("state", "crate::pb::BookState"),
            "crate::pb::ListByStateRequest",
            "crate::pb::ListByStateResponse",
            None,
        );
        generator.add_method(
            rule("ListByStatePath", HttpMethod::GET, "/v1/{state=states/**}").path_field_enum("state", "crate::pb::BookState"),
            "crate::pb::ListByStateRequest",
            "crate::pb::ListByStateResponse",
            None,
        );

        let file: syn::File = syn::parse2(generator.generate(CodegenOptions::default())).expect("generated service must be valid Rust");
        let pretty = prettyplease::unparse(&file);
        let flat: String = pretty.split_whitespace().collect();
        assert!(
            flat.contains(
                "request.state=::rest_over_grpc::codegen_helpers::parse_path_enum_value(__cap0,crate::pb::BookState::from_str_name"
            ),
            "{pretty}"
        );
        assert!(
            flat.contains(
                "request.state=::rest_over_grpc::codegen_helpers::parse_reserved_path_enum_value(__cap0,crate::pb::BookState::from_str_name"
            ),
            "{pretty}"
        );
        assert!(flat.contains(".into();"), "{pretty}");
    }

    #[cfg_attr(
        miri,
        ignore = "full descriptor-to-code generation and token/OpenAPI rendering exceed the Miri budget; native and cargo careful cover generation, while pure rule and binding checks run under Miri"
    )]
    #[test]
    fn path_variable_named_like_a_transcoder_local_does_not_collide() {
        let mut generator = ServiceDefinition::new("Library", None);
        generator.add_method(
            rule("Get", HttpMethod::GET, "/v1/{request}"),
            "crate::pb::GetRequest",
            "crate::pb::Resp",
            None,
        );

        let file: syn::File = syn::parse2(generator.generate(CodegenOptions::default())).expect("generated service must be valid Rust");
        let flat: String = prettyplease::unparse(&file).split_whitespace().collect();
        assert!(flat.contains("{request:__cap0}=>"), "{flat}");
        assert!(
            flat.contains("request.request=::rest_over_grpc::codegen_helpers::parse_path_field(__cap0"),
            "{flat}"
        );
    }

    #[cfg_attr(
        miri,
        ignore = "full descriptor-to-code generation and token/OpenAPI rendering exceed the Miri budget; native and cargo careful cover generation, while pure rule and binding checks run under Miri"
    )]
    #[test]
    fn keyword_path_segment_pokes_through_a_raw_identifier() {
        let mut generator = ServiceDefinition::new("Library", None);
        generator.add_method(
            rule("GetTyped", HttpMethod::GET, "/v1/{msg.type}"),
            "crate::pb::GetTypedRequest",
            "crate::pb::Resp",
            None,
        );

        let file: syn::File = syn::parse2(generator.generate(CodegenOptions::default())).expect("generated service must be valid Rust");
        let flat: String = prettyplease::unparse(&file).split_whitespace().collect();
        assert!(
            flat.contains(".r#type=::rest_over_grpc::codegen_helpers::parse_path_field(__cap0"),
            "{flat}"
        );
    }

    #[cfg_attr(
        miri,
        ignore = "full descriptor-to-code generation and token/OpenAPI rendering exceed the Miri budget; native and cargo careful cover generation, while pure rule and binding checks run under Miri"
    )]
    #[test]
    fn affix_path_segment_is_captured_and_poked() {
        let template =
            PathTemplate::parse("/v1/images/img-{id}.png", Grammar::default().with_segment_affixes()).expect("valid extended template");
        let mut generator = ServiceDefinition::new("Library", None);
        generator.add_method(
            HttpRule::new("GetImage", HttpMethod::GET, template),
            "crate::pb::GetImageRequest",
            "crate::pb::Resp",
            None,
        );

        let file: syn::File = syn::parse2(generator.generate(CodegenOptions::default())).expect("generated service must be valid Rust");
        let flat: String = prettyplease::unparse(&file).split_whitespace().collect();
        assert!(
            flat.contains("request.id=::rest_over_grpc::codegen_helpers::parse_path_field(__cap0"),
            "{flat}"
        );
    }

    #[cfg_attr(
        miri,
        ignore = "full descriptor-to-code generation and token/OpenAPI rendering exceed the Miri budget; native and cargo careful cover generation, while pure rule and binding checks run under Miri"
    )]
    #[test]
    fn generates_valid_service_code() {
        let mut generator = ServiceDefinition::new("Library", None);
        generator
            .add_method(
                rule("GetShelf", HttpMethod::GET, "/v1/shelves/{shelf}"),
                "crate::pb::GetShelfRequest",
                "crate::pb::Shelf",
                None,
            )
            .add_method(
                rule("CreateShelf", HttpMethod::POST, "/v1/shelves"),
                "crate::pb::CreateShelfRequest",
                "crate::pb::Shelf",
                None,
            );

        let file: syn::File = syn::parse2(generator.generate(CodegenOptions::default())).expect("generated service must be valid Rust");
        let pretty = prettyplease::unparse(&file);
        assert!(pretty.contains("pub trait Library"));
        assert!(pretty.contains("fn get_shelf"));
        assert!(pretty.contains("fn try_transcode"));
        assert!(pretty.contains("GetShelfRequest"));
    }

    #[cfg_attr(
        miri,
        ignore = "full descriptor-to-code generation and token/OpenAPI rendering exceed the Miri budget; native and cargo careful cover generation, while pure rule and binding checks run under Miri"
    )]
    #[test]
    fn service_doc_documents_the_trait() {
        let documented = ServiceDefinition::new("Library", Some(" A library service.\n Second line.".to_owned()))
            .trait_code()
            .to_string();
        assert!(documented.contains("A library service."), "{documented}");
        assert!(documented.contains("Second line."), "{documented}");

        let undocumented = ServiceDefinition::new("Library", None).trait_code().to_string();
        assert!(!undocumented.contains("#[doc"), "{undocumented}");
        assert!(!undocumented.contains("doc ="), "{undocumented}");
    }

    #[cfg_attr(
        miri,
        ignore = "full descriptor-to-code generation and token/OpenAPI rendering exceed the Miri budget; native and cargo careful cover generation, while pure rule and binding checks run under Miri"
    )]
    #[test]
    fn generates_streaming_transcode_for_server_streaming_methods() {
        let mut generator = ServiceDefinition::new("Library", None);
        generator
            .add_server_streaming_method(
                rule("StreamShelves", HttpMethod::GET, "/v1/shelves:stream"),
                "crate::pb::ListShelvesRequest",
                "crate::pb::Shelf",
                None,
            )
            .add_method(
                rule("GetShelf", HttpMethod::GET, "/v1/shelves/{shelf}"),
                "crate::pb::GetShelfRequest",
                "crate::pb::Shelf",
                None,
            );

        let file: syn::File =
            syn::parse2(generator.generate(CodegenOptions::default())).expect("generated streaming service must be valid Rust");
        let pretty = prettyplease::unparse(&file);
        assert!(pretty.contains("fn stream_shelves"));
        assert!(pretty.contains("fn try_transcode"));
        assert!(!pretty.contains("fn try_transcode_streaming"));
        assert!(pretty.replace(' ', "").contains("StreamingResponse::encode_response"));
    }

    #[cfg_attr(
        miri,
        ignore = "full descriptor-to-code generation and token/OpenAPI rendering exceed the Miri budget; native and cargo careful cover generation, while pure rule and binding checks run under Miri"
    )]
    #[test]
    fn additional_bindings_keep_their_own_body_mappings() {
        let primary = HttpRule::new("Update", HttpMethod::PATCH, template("/v1/items/{id}"))
            .request_body(RequestBody::Whole)
            .response_body(ResponseBody::Field("item".into()))
            .add_binding(
                Binding::new(HttpMethod::POST, template("/v1/alternate/{id}"))
                    .request_body(RequestBody::Field("item".into()))
                    .response_body(ResponseBody::Whole),
            );
        let mut generator = ServiceDefinition::new("Library", None);
        generator.add_method(primary, "crate::pb::UpdateRequest", "crate::pb::UpdateResponse", None);

        let file: syn::File = syn::parse2(generator.generate(CodegenOptions::default())).expect("generated code");
        let flat: String = prettyplease::unparse(&file).split_whitespace().collect();
        let primary_start = flat.find("Route::Update_0{id:__cap0}=>").expect("primary arm");
        let additional_start = flat.find("Route::Update_0_b1{id:__cap0}=>").expect("additional arm");
        let primary_arm = &flat[primary_start..additional_start];
        let additional_arm = &flat[additional_start..];

        assert!(primary_arm.contains("RequestBodyKind::Whole"), "{primary_arm}");
        assert!(
            primary_arm.contains("ResponseBodyKind::Field{name:\"item\",default:\"null\","),
            "{primary_arm}"
        );
        assert!(additional_arm.contains("RequestBodyKind::Field(\"item\","), "{additional_arm}");
        assert!(additional_arm.contains("ResponseBodyKind::Whole"), "{additional_arm}");
    }

    #[cfg_attr(
        miri,
        ignore = "full descriptor-to-code generation and token/OpenAPI rendering exceed the Miri budget; native and cargo careful cover generation, while pure rule and binding checks run under Miri"
    )]
    #[test]
    fn multi_segment_captures_use_reserved_expansion_decoding() {
        let mut generator = ServiceDefinition::new("Library", None);
        generator.add_method(
            rule("Get", HttpMethod::GET, "/v1/{name=items/**}"),
            "crate::pb::GetRequest",
            "crate::pb::Response",
            None,
        );

        let flat = generator.generate(CodegenOptions::default()).to_string().replace(' ', "");
        assert!(flat.contains("parse_reserved_path_field(__cap0"), "{flat}");
    }

    #[test]
    fn reserved_capture_conditions_are_independent() {
        let multi_segment = PathTemplate::parse("/v1/{name=items/*}", Grammar::default()).expect("valid multi-segment capture");
        assert_eq!(capture_signature(&multi_segment).1, [true]);

        let rest_only = PathTemplate::parse("/v1/{name=**}", Grammar::default()).expect("valid rest capture");
        assert_eq!(capture_signature(&rest_only).1, [true]);
    }

    #[cfg_attr(
        miri,
        ignore = "full descriptor-to-code generation and token/OpenAPI rendering exceed the Miri budget; native and cargo careful cover generation, while pure rule and binding checks run under Miri"
    )]
    #[test]
    fn tonic_bridge_streams_server_streaming_methods() {
        let mut generator = ServiceDefinition::new("Library", None);
        generator.add_server_streaming_method(
            rule("StreamShelves", HttpMethod::GET, "/v1/shelves:stream"),
            "crate::pb::ListShelvesRequest",
            "crate::pb::Shelf",
            None,
        );

        let bridge = generator.tonic_bridge();
        let _: syn::File = syn::parse2(bridge.clone()).expect("streaming bridge must be valid Rust");
        let flat = bridge.to_string().replace(' ', "");

        assert!(flat.contains(
            "asyncfnstream_shelves(&self,request:crate::pb::ListShelvesRequest,cx:&mut::rest_over_grpc::handling::Context,)->::core::result::Result<::rest_over_grpc::handling::ResponseStream<crate::pb::Shelf>,::rest_over_grpc::handling::Status,>"
        ));
        assert!(flat.contains("::rest_over_grpc::codegen_helpers::map_stream_status("));
        assert!(flat.contains(".into_parts()"));
        assert!(flat.contains("cx.merge_response_headers(__metadata.into_headers())"));
        assert!(flat.contains("(self.guard)(__request.metadata())"));
        assert!(flat.contains("__rest_over_grpc_library_convert_status"));
        assert!(flat.contains("::tonic::metadata::MetadataMap::from_headers(cx.take_request_headers())"));
    }

    #[cfg_attr(
        miri,
        ignore = "full descriptor-to-code generation and token/OpenAPI rendering exceed the Miri budget; native and cargo careful cover generation, while pure rule and binding checks run under Miri"
    )]
    #[test]
    fn tonic_bridge_forwards_to_server_trait() {
        let mut generator = ServiceDefinition::new("Library", None);
        generator.add_method(
            rule("GetShelf", HttpMethod::GET, "/v1/shelves/{shelf}"),
            "crate::pb::GetShelfRequest",
            "crate::pb::Shelf",
            None,
        );

        let bridge = generator.tonic_bridge();
        let file: syn::File = syn::parse2(bridge).expect("bridge must be valid Rust");
        let pretty = prettyplease::unparse(&file);

        assert!(pretty.contains("impl<T, G> super::Library for LibraryRestBridge<T, G>"));
        assert!(pretty.contains("T: super::library_server::Library"));
        assert!(pretty.contains("pub fn externally_authenticated"));
        assert!(pretty.contains("pub fn with_guard"));
        assert!(pretty.contains("tonic::Request::new(request)"));
        assert!(pretty.contains("MetadataMap::from_headers"));
        assert!(pretty.contains("request_headers()"));
        assert!(pretty.contains("response.into_parts()"));
        assert!(pretty.contains("merge_response_headers"));
        assert!(pretty.contains("rest_over_grpc::handling::Status::new"));
        assert!(pretty.contains("Code::from_i32"));
    }

    #[cfg_attr(
        miri,
        ignore = "full descriptor-to-code generation and token/OpenAPI rendering exceed the Miri budget; native and cargo careful cover generation, while pure rule and binding checks run under Miri"
    )]
    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "asserts exact pretty-printed generated code for unary and streaming tonic bridge handlers"
    )]
    fn tonic_bridge_forwards_request_extensions_in_unary_and_streaming_handlers() {
        let mut library = ServiceDefinition::new("Library", None);
        library.add_method(
            rule("GetShelf", HttpMethod::GET, "/v1/shelves/{shelf}"),
            "crate::pb::GetShelfRequest",
            "crate::pb::Shelf",
            None,
        );
        library.add_server_streaming_method(
            rule("StreamShelves", HttpMethod::GET, "/v1/shelves:stream"),
            "crate::pb::ListShelvesRequest",
            "crate::pb::Shelf",
            None,
        );

        let file: syn::File = syn::parse2(library.tonic_bridge()).unwrap();
        let bridge_mod = file
            .items
            .iter()
            .find_map(|item| match item {
                syn::Item::Mod(m) if m.ident == "__rest_over_grpc_bridge_Library" => Some(m),
                _ => None,
            })
            .unwrap();
        let trait_impl = bridge_mod
            .content
            .as_ref()
            .unwrap()
            .1
            .iter()
            .find_map(|item| match item {
                syn::Item::Impl(imp)
                    if imp
                        .trait_
                        .as_ref()
                        .is_some_and(|(path, _)| path.segments.last().is_some_and(|seg| seg.ident == "Library")) =>
                {
                    Some(imp.clone())
                }
                _ => None,
            })
            .unwrap();
        let impl_file: syn::File = syn::parse2(quote! { #trait_impl }).unwrap();
        let actual = prettyplease::unparse(&impl_file);
        let expected = r#"#[allow(
    clippy::all,
    clippy::pedantic,
    clippy::nursery,
    clippy::restriction,
    dead_code,
    unused,
    reason = "code generated by rest_over_grpc::build"
)]
impl<T, G> super::Library for LibraryRestBridge<T, G>
where
    T: super::library_server::Library,
    G: ::core::ops::Fn(
            &::tonic::metadata::MetadataMap,
        ) -> ::core::result::Result<(), ::tonic::Status> + ::core::marker::Send
        + ::core::marker::Sync,
{
    async fn get_shelf(
        &self,
        request: crate::pb::GetShelfRequest,
        cx: &mut ::rest_over_grpc::handling::Context,
    ) -> ::core::result::Result<crate::pb::Shelf, ::rest_over_grpc::handling::Status> {
        let mut __request = ::tonic::Request::new(request);
        *__request.metadata_mut() = ::tonic::metadata::MetadataMap::from_headers(
            cx.take_request_headers(),
        );
        *__request.extensions_mut() = cx.take_request_extensions();
        (self.guard)(__request.metadata())
            .map_err(|status| {
                cx.merge_response_headers(status.metadata().clone().into_headers());
                Self::__rest_over_grpc_library_convert_status(status)
            })?;
        match <T as super::library_server::Library>::get_shelf(&self.service, __request)
            .await
        {
            ::core::result::Result::Ok(response) => {
                let (__metadata, __message, _) = response.into_parts();
                cx.merge_response_headers(__metadata.into_headers());
                ::core::result::Result::Ok(__message)
            }
            ::core::result::Result::Err(status) => {
                cx.merge_response_headers(status.metadata().clone().into_headers());
                ::core::result::Result::Err(
                    Self::__rest_over_grpc_library_convert_status(status),
                )
            }
        }
    }
    async fn stream_shelves(
        &self,
        request: crate::pb::ListShelvesRequest,
        cx: &mut ::rest_over_grpc::handling::Context,
    ) -> ::core::result::Result<
        ::rest_over_grpc::handling::ResponseStream<crate::pb::Shelf>,
        ::rest_over_grpc::handling::Status,
    > {
        let mut __request = ::tonic::Request::new(request);
        *__request.metadata_mut() = ::tonic::metadata::MetadataMap::from_headers(
            cx.take_request_headers(),
        );
        *__request.extensions_mut() = cx.take_request_extensions();
        (self.guard)(__request.metadata())
            .map_err(|status| {
                cx.merge_response_headers(status.metadata().clone().into_headers());
                Self::__rest_over_grpc_library_convert_status(status)
            })?;
        let (__metadata, __stream, _) = <T as super::library_server::Library>::stream_shelves(
                &self.service,
                __request,
            )
            .await
            .map_err(|status| {
                cx.merge_response_headers(status.metadata().clone().into_headers());
                Self::__rest_over_grpc_library_convert_status(status)
            })?
            .into_parts();
        cx.merge_response_headers(__metadata.into_headers());
        ::core::result::Result::Ok(
            ::std::boxed::Box::pin(
                ::rest_over_grpc::codegen_helpers::map_stream_status(
                    __stream,
                    Self::__rest_over_grpc_library_convert_stream_status
                        as fn(::tonic::Status) -> ::rest_over_grpc::handling::Status,
                ),
            ),
        )
    }
}
"#;
        assert_eq!(actual, expected);
    }

    // Intentional codegen-snapshot tradeoff: exact pretty-printed output
    // assertions pin the generated builder API, trait bounds, doc comments,
    // and single-/multi-service token layout against accidental regressions
    // (including the full `generate_transcoder` concatenation check below).
    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "asserts exact pretty-printed generated code for single- and multi-service builders"
    )]
    fn transcoder_tonic_builder_emits_exact_single_and_multi_service_builders() {
        let mut library = ServiceDefinition::new("Library", None);
        library.add_method(
            rule("GetShelf", HttpMethod::GET, "/v1/shelves/{shelf}"),
            "crate::pb::GetShelfRequest",
            "crate::pb::Shelf",
            None,
        );
        let mut books = ServiceDefinition::new("Books", None);
        books.add_method(
            rule("GetBook", HttpMethod::GET, "/v1/books/{book}"),
            "crate::pb::GetBookRequest",
            "crate::pb::Book",
            None,
        );

        assert!(transcoder_tonic_builder(&[]).is_empty());

        let single_tokens = transcoder_tonic_builder(std::slice::from_ref(&library));
        let single_pretty = prettyplease::unparse(&syn::parse2(single_tokens).unwrap());
        let expected_single = r#"/// Unarmed builder returned by [`Transcoder::from_tonic`].
///
/// Does not implement [`Transcode`](::rest_over_grpc::transcoding::Transcode)
/// until armed with [`with_guard`](Self::with_guard) or
/// [`externally_authenticated`](Self::externally_authenticated) (or via
/// [`TranscodeBuilder`](::rest_over_grpc::transcoding::TranscodeBuilder)).
#[derive(Clone)]
#[allow(
    clippy::all,
    clippy::pedantic,
    clippy::nursery,
    clippy::restriction,
    dead_code,
    unused,
    missing_debug_implementations,
    reason = "code generated by rest_over_grpc::build"
)]
pub struct TonicTranscoderBuilder<H0> {
    h0: H0,
}
#[allow(
    clippy::all,
    clippy::pedantic,
    clippy::nursery,
    clippy::restriction,
    dead_code,
    unused,
    reason = "code generated by rest_over_grpc::build"
)]
impl<
    H0,
> Transcoder<
    library::__rest_over_grpc_bridge_Library::LibraryRestBridge<
        H0,
        fn(
            &::tonic::metadata::MetadataMap,
        ) -> ::core::result::Result<(), ::tonic::Status>,
    >,
>
where
    H0: library::library_server::Library,
{
    /// Starts building a [`Transcoder`] around a `tonic` `Library` service implementation.
    ///
    /// Pass the handler for `Library` directly.
    ///
    /// Call [`TonicTranscoderBuilder::with_guard`] or
    /// [`TonicTranscoderBuilder::externally_authenticated`] (or pass
    /// the returned builder to a [`TranscodeBuilder`](::rest_over_grpc::transcoding::TranscodeBuilder)
    /// consumer) to arm the transcoder.
    #[must_use]
    pub fn from_tonic(h0: H0) -> TonicTranscoderBuilder<H0> {
        TonicTranscoderBuilder { h0 }
    }
}
#[allow(
    clippy::all,
    clippy::pedantic,
    clippy::nursery,
    clippy::restriction,
    dead_code,
    unused,
    reason = "code generated by rest_over_grpc::build"
)]
impl<H0> TonicTranscoderBuilder<H0>
where
    H0: library::library_server::Library,
{
    /// Arms this builder with an explicit REST authorization guard that
    /// checks request metadata before invoking any `tonic` handler.
    ///
    /// Moves `guard` directly into the generated service bridge.
    #[must_use]
    pub fn with_guard<G>(
        self,
        guard: G,
    ) -> Transcoder<library::__rest_over_grpc_bridge_Library::LibraryRestBridge<H0, G>>
    where
        G: ::core::ops::Fn(
                &::tonic::metadata::MetadataMap,
            ) -> ::core::result::Result<(), ::tonic::Status> + ::core::marker::Send
            + ::core::marker::Sync,
    {
        Transcoder::new(
            library::__rest_over_grpc_bridge_Library::LibraryRestBridge::with_guard(
                self.h0,
                guard,
            ),
        )
    }
    /// Arms this builder by acknowledging that authorization is
    /// enforced externally before requests reach the transcoder.
    ///
    /// Tonic transport interceptors do not run on REST calls. Only call
    /// this when an upstream REST layer enforces equivalent
    /// authentication and authorization before requests reach the
    /// transcoder. See
    /// [`TranscodeBuilder::externally_authenticated`](::rest_over_grpc::transcoding::TranscodeBuilder::externally_authenticated).
    #[must_use]
    pub fn externally_authenticated(
        self,
    ) -> Transcoder<
        library::__rest_over_grpc_bridge_Library::LibraryRestBridge<
            H0,
            fn(
                &::tonic::metadata::MetadataMap,
            ) -> ::core::result::Result<(), ::tonic::Status>,
        >,
    > {
        Transcoder::new(
            library::__rest_over_grpc_bridge_Library::LibraryRestBridge::externally_authenticated(
                self.h0,
            ),
        )
    }
}
#[allow(
    clippy::all,
    clippy::pedantic,
    clippy::nursery,
    clippy::restriction,
    dead_code,
    unused,
    reason = "code generated by rest_over_grpc::build"
)]
impl<H0> ::rest_over_grpc::transcoding::TranscodeBuilder for TonicTranscoderBuilder<H0>
where
    H0: library::library_server::Library,
{
    type Output = Transcoder<
        library::__rest_over_grpc_bridge_Library::LibraryRestBridge<
            H0,
            fn(
                &::tonic::metadata::MetadataMap,
            ) -> ::core::result::Result<(), ::tonic::Status>,
        >,
    >;
    fn externally_authenticated(self) -> Self::Output {
        Self::externally_authenticated(self)
    }
}
"#;
        assert_eq!(single_pretty, expected_single);

        let multi_tokens = transcoder_tonic_builder(&[library.clone(), books]);
        let multi_pretty = prettyplease::unparse(&syn::parse2(multi_tokens).unwrap());
        let expected_multi = r#"/// Unarmed builder returned by [`Transcoder::from_tonic`].
///
/// Does not implement [`Transcode`](::rest_over_grpc::transcoding::Transcode)
/// until armed with [`with_guard`](Self::with_guard) or
/// [`externally_authenticated`](Self::externally_authenticated) (or via
/// [`TranscodeBuilder`](::rest_over_grpc::transcoding::TranscodeBuilder)).
#[derive(Clone)]
#[allow(
    clippy::all,
    clippy::pedantic,
    clippy::nursery,
    clippy::restriction,
    dead_code,
    unused,
    missing_debug_implementations,
    reason = "code generated by rest_over_grpc::build"
)]
pub struct TonicTranscoderBuilder<H0, H1> {
    h0: H0,
    h1: H1,
}
#[allow(
    clippy::all,
    clippy::pedantic,
    clippy::nursery,
    clippy::restriction,
    dead_code,
    unused,
    reason = "code generated by rest_over_grpc::build"
)]
impl<
    H0,
    H1,
> Transcoder<
    library::__rest_over_grpc_bridge_Library::LibraryRestBridge<
        H0,
        fn(
            &::tonic::metadata::MetadataMap,
        ) -> ::core::result::Result<(), ::tonic::Status>,
    >,
    books::__rest_over_grpc_bridge_Books::BooksRestBridge<
        H1,
        fn(
            &::tonic::metadata::MetadataMap,
        ) -> ::core::result::Result<(), ::tonic::Status>,
    >,
>
where
    H0: library::library_server::Library,
    H1: books::books_server::Books,
{
    /// Starts building a [`Transcoder`] around `tonic` service implementations.
    ///
    /// Pass a tuple of handlers in the same service order as [`Transcoder::new`]:
    ///
    /// - `0`: `Library`
    /// - `1`: `Books`
    ///
    /// Call [`TonicTranscoderBuilder::with_guard`] or
    /// [`TonicTranscoderBuilder::externally_authenticated`] (or pass
    /// the returned builder to a [`TranscodeBuilder`](::rest_over_grpc::transcoding::TranscodeBuilder)
    /// consumer) to arm the transcoder.
    #[must_use]
    pub fn from_tonic((h0, h1): (H0, H1)) -> TonicTranscoderBuilder<H0, H1> {
        TonicTranscoderBuilder { h0, h1 }
    }
}
#[allow(
    clippy::all,
    clippy::pedantic,
    clippy::nursery,
    clippy::restriction,
    dead_code,
    unused,
    reason = "code generated by rest_over_grpc::build"
)]
impl<H0, H1> TonicTranscoderBuilder<H0, H1>
where
    H0: library::library_server::Library,
    H1: books::books_server::Books,
{
    /// Arms this builder with an explicit REST authorization guard that
    /// checks request metadata before invoking any `tonic` handler.
    ///
    /// Each generated service bridge owns a guard: `guard` is cloned for
    /// all but the last bridge and moved into the last, so `G` must
    /// implement [`Clone`](::core::clone::Clone). Whether bridges share
    /// underlying state depends on `G`'s `Clone` implementation.
    #[must_use]
    pub fn with_guard<G>(
        self,
        guard: G,
    ) -> Transcoder<
        library::__rest_over_grpc_bridge_Library::LibraryRestBridge<H0, G>,
        books::__rest_over_grpc_bridge_Books::BooksRestBridge<H1, G>,
    >
    where
        G: ::core::ops::Fn(
                &::tonic::metadata::MetadataMap,
            ) -> ::core::result::Result<(), ::tonic::Status> + ::core::clone::Clone
            + ::core::marker::Send + ::core::marker::Sync,
    {
        Transcoder::new(
            library::__rest_over_grpc_bridge_Library::LibraryRestBridge::with_guard(
                self.h0,
                ::core::clone::Clone::clone(&guard),
            ),
            books::__rest_over_grpc_bridge_Books::BooksRestBridge::with_guard(
                self.h1,
                guard,
            ),
        )
    }
    /// Arms this builder by acknowledging that authorization is
    /// enforced externally before requests reach the transcoder.
    ///
    /// Tonic transport interceptors do not run on REST calls. Only call
    /// this when an upstream REST layer enforces equivalent
    /// authentication and authorization before requests reach the
    /// transcoder. See
    /// [`TranscodeBuilder::externally_authenticated`](::rest_over_grpc::transcoding::TranscodeBuilder::externally_authenticated).
    #[must_use]
    pub fn externally_authenticated(
        self,
    ) -> Transcoder<
        library::__rest_over_grpc_bridge_Library::LibraryRestBridge<
            H0,
            fn(
                &::tonic::metadata::MetadataMap,
            ) -> ::core::result::Result<(), ::tonic::Status>,
        >,
        books::__rest_over_grpc_bridge_Books::BooksRestBridge<
            H1,
            fn(
                &::tonic::metadata::MetadataMap,
            ) -> ::core::result::Result<(), ::tonic::Status>,
        >,
    > {
        Transcoder::new(
            library::__rest_over_grpc_bridge_Library::LibraryRestBridge::externally_authenticated(
                self.h0,
            ),
            books::__rest_over_grpc_bridge_Books::BooksRestBridge::externally_authenticated(
                self.h1,
            ),
        )
    }
}
#[allow(
    clippy::all,
    clippy::pedantic,
    clippy::nursery,
    clippy::restriction,
    dead_code,
    unused,
    reason = "code generated by rest_over_grpc::build"
)]
impl<H0, H1> ::rest_over_grpc::transcoding::TranscodeBuilder
for TonicTranscoderBuilder<H0, H1>
where
    H0: library::library_server::Library,
    H1: books::books_server::Books,
{
    type Output = Transcoder<
        library::__rest_over_grpc_bridge_Library::LibraryRestBridge<
            H0,
            fn(
                &::tonic::metadata::MetadataMap,
            ) -> ::core::result::Result<(), ::tonic::Status>,
        >,
        books::__rest_over_grpc_bridge_Books::BooksRestBridge<
            H1,
            fn(
                &::tonic::metadata::MetadataMap,
            ) -> ::core::result::Result<(), ::tonic::Status>,
        >,
    >;
    fn externally_authenticated(self) -> Self::Output {
        Self::externally_authenticated(self)
    }
}
"#;
        assert_eq!(multi_pretty, expected_multi);

        let with_bridge = prettyplease::unparse(&syn::parse2(generate_transcoder(std::slice::from_ref(&library), true)).unwrap());
        let without_bridge = prettyplease::unparse(&syn::parse2(generate_transcoder(std::slice::from_ref(&library), false)).unwrap());
        assert_eq!(with_bridge, format!("{without_bridge}{single_pretty}"));
    }

    #[test]
    fn generate_gates_the_tonic_bridge_on_the_flag() {
        let mut definition = ServiceDefinition::new("Library", None);
        definition.add_method(
            rule("GetShelf", HttpMethod::GET, "/v1/shelves/{shelf}"),
            "crate::pb::GetShelfRequest",
            "crate::pb::Shelf",
            None,
        );

        assert!(
            !definition
                .generate(CodegenOptions::default())
                .to_string()
                .replace(' ', "")
                .contains("library_server::Library")
        );

        assert!(
            definition
                .generate(CodegenOptions { emit_tonic: true })
                .to_string()
                .replace(' ', "")
                .contains("library_server::Library")
        );
    }

    #[cfg_attr(
        miri,
        ignore = "full descriptor-to-code generation and token/OpenAPI rendering exceed the Miri budget; native and cargo careful cover generation, while pure rule and binding checks run under Miri"
    )]
    #[test]
    fn generate_always_emits_send_bounds() {
        let mut definition = ServiceDefinition::new("Library", None);
        definition.add_method(
            rule("GetShelf", HttpMethod::GET, "/v1/shelves/{shelf}"),
            "crate::pb::GetShelfRequest",
            "crate::pb::Shelf",
            None,
        );

        let code = definition.generate(CodegenOptions::default()).to_string();
        assert!(code.contains("Send + :: core :: marker :: Sync") || code.contains("Send + ::core::marker::Sync"));
        assert!(code.matches("marker :: Send").count() >= 2);
    }

    #[cfg_attr(
        miri,
        ignore = "full descriptor-to-code generation and token/OpenAPI rendering exceed the Miri budget; native and cargo careful cover generation, while pure rule and binding checks run under Miri"
    )]
    #[test]
    fn invalid_type_path_yields_compile_error() {
        let mut generator = ServiceDefinition::new("S", None);
        generator.add_method(rule("Run", HttpMethod::GET, "/v1/x"), "crate::Resp (", "crate::Resp", None);
        let pretty =
            prettyplease::unparse(&syn::parse2(generator.generate(CodegenOptions::default())).expect("still parses with compile_error!"));
        assert!(pretty.contains("compile_error!"));
    }

    #[cfg_attr(
        miri,
        ignore = "full descriptor-to-code generation and token/OpenAPI rendering exceed the Miri budget; native and cargo careful cover generation, while pure rule and binding checks run under Miri"
    )]
    #[test]
    fn response_body_and_body_field_kinds_are_generated() {
        let create = HttpRule::new("CreateBook", HttpMethod::POST, template("/v1/books"))
            .request_body(RequestBody::Whole)
            .response_body(ResponseBody::Field("book".into()));
        let update =
            HttpRule::new("UpdateBook", HttpMethod::PATCH, template("/v1/books/{book}")).request_body(RequestBody::Field("book".into()));

        let mut generator = ServiceDefinition::new("Library", None);
        generator
            .add_method(create, "crate::pb::CreateBookRequest", "crate::pb::Book", None)
            .add_method(update, "crate::pb::UpdateBookRequest", "crate::pb::Book", None);

        let tokens = generator.generate(CodegenOptions::default());
        let _: syn::File = syn::parse2(tokens.clone()).expect("generated service must be valid Rust");
        let flat = tokens.to_string().replace(' ', "");
        assert!(flat.contains("RequestBodyKind::Whole"));
        assert!(flat.contains("RequestBodyKind::Field(\"book\")"));
        assert!(flat.contains("ResponseBodyKind::Field{name:\"book\",default:\"null\"}"));
    }

    #[cfg_attr(
        miri,
        ignore = "full descriptor-to-code generation and token/OpenAPI rendering exceed the Miri budget; native and cargo careful cover generation, while pure rule and binding checks run under Miri"
    )]
    #[test]
    fn invalid_response_type_path_yields_compile_error() {
        let mut generator = ServiceDefinition::new("S", None);
        generator.add_method(rule("Run", HttpMethod::GET, "/v1/x"), "crate::Req", "crate::Resp (", None);
        let pretty =
            prettyplease::unparse(&syn::parse2(generator.generate(CodegenOptions::default())).expect("still parses with compile_error!"));
        assert!(pretty.contains("invalid type path generated for a service method"));
    }

    #[cfg_attr(
        miri,
        ignore = "full descriptor-to-code generation and token/OpenAPI rendering exceed the Miri budget; native and cargo careful cover generation, while pure rule and binding checks run under Miri"
    )]
    #[test]
    fn default_bodies_use_default_transcoding_kinds() {
        let mut generator = ServiceDefinition::new("S", None);
        generator.add_method(rule("Run", HttpMethod::GET, "/v1/x"), "crate::Req", "crate::Resp", None);

        let tokens = generator.generate(CodegenOptions::default());
        let _: syn::File = syn::parse2(tokens.clone()).expect("generated service must be valid Rust");
        let flat = tokens.to_string().replace(' ', "");
        assert!(flat.contains("RequestBodyKind::None"));
        assert!(flat.contains("ResponseBodyKind::Whole"));
    }
}
