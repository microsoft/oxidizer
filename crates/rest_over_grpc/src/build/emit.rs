// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Static REST router code generation.
//!
//! This module lowers gRPC-specific [`HttpRule`]s and [`Route`]s into
//! [`routerama_build::Route`]s and points the generated code at the
//! `rest_over_grpc` runtime re-export.

use proc_macro2::TokenStream;
use quote::quote;
use routerama_build::Generator;

#[cfg(all(test, not(miri)))]
use super::http_rule::HttpRule;
use super::route::Route;

/// The runtime path the generated router uses to reach the [`routerama`] scan
/// primitives (`scan_segments`, `split_verb`), which `rest_over_grpc`
/// re-exports.
///
/// [`routerama`]: https://crates.io/crates/routerama
fn runtime_path() -> TokenStream {
    quote! { ::rest_over_grpc::codegen_helpers }
}

/// Lowers a [`Route`] to the [`routerama_build::Route`] the router codegen
/// consumes: the route's RPC becomes the route name; body/response-body
/// configuration is irrelevant to routing and dropped here.
fn route_to_routerama(route: &Route) -> routerama_build::Route {
    routerama_build::Route::new(route.rpc().to_owned(), route.method().as_str(), route.template())
}

/// Generates a standalone router for unit tests that exercise bare route emission.
#[must_use]
#[cfg(all(test, not(miri)))]
fn generate_router(rules: impl IntoIterator<Item = HttpRule>) -> TokenStream {
    let routes: Vec<Route> = rules.into_iter().flat_map(HttpRule::lower).collect();
    generate_router_with_visibility(&routes, true)
}

/// Emits the router with a public or private `resolve` function.
///
/// The generated `Transcoder` embeds the router (merged across all services)
/// inside its `try_transcode` method and requests a private resolver so
/// `resolve` stays an implementation detail.
pub(crate) fn generate_router_with_visibility(routes: &[Route], public: bool) -> TokenStream {
    let mut generator = Generator::new("Route", public);
    generator.runtime_path(runtime_path());
    generator.add_all(routes.iter().map(route_to_routerama));
    generator.generate()
}

#[cfg(test)]
mod tests {
    use http_path_template::{Grammar, PathTemplate};
    use routerama::HttpMethod;

    use super::*;
    use crate::build::Binding;

    fn rules(specs: &[(&str, HttpMethod, &str)]) -> Vec<HttpRule> {
        specs
            .iter()
            .map(|(rpc, method, pattern)| {
                let template = PathTemplate::parse(pattern, Grammar::default()).expect("valid rule");
                HttpRule::new(*rpc, method.clone(), template)
            })
            .collect()
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "router token rendering and syntax formatting exceed the Miri budget; native and cargo careful cover generated code"
    )]
    fn generated_code_is_valid_rust_and_uses_the_rest_runtime() {
        let code = generate_router(rules(&[
            ("GetShelf", HttpMethod::GET, "/v1/shelves/{shelf}"),
            ("ListBooks", HttpMethod::GET, "/v1/shelves/{shelf}/books"),
            ("CreateBook", HttpMethod::POST, "/v1/shelves/{shelf}/books"),
            ("GetName", HttpMethod::GET, "/v1/{name=shelves/*/books/**}"),
        ]));
        let file: syn::File = syn::parse2(code).expect("generated router must be syntactically valid Rust");
        let pretty = prettyplease::unparse(&file);
        assert!(pretty.contains("pub fn resolve"));
        assert!(pretty.contains("\"GetShelf\""));
        assert!(pretty.contains("rest_over_grpc :: codegen_helpers") || pretty.contains("rest_over_grpc::codegen_helpers"));
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "router token rendering and syntax formatting exceed the Miri budget; native and cargo careful cover generated code"
    )]
    fn embedded_router_can_be_emitted_private() {
        let routes: Vec<Route> = rules(&[("GetShelf", HttpMethod::GET, "/v1/shelves/{shelf}")])
            .into_iter()
            .flat_map(HttpRule::lower)
            .collect();
        let code = generate_router_with_visibility(&routes, false).to_string();
        assert!(code.contains("fn resolve"));
        assert!(!code.contains("pub fn resolve"));
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "router token rendering and syntax formatting exceed the Miri budget; native and cargo careful cover generated code"
    )]
    fn empty_router_is_valid() {
        let file: syn::File = syn::parse2(generate_router(std::iter::empty())).expect("valid");
        let pretty = prettyplease::unparse(&file);
        assert!(pretty.contains("resolve"));
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "router token rendering and syntax formatting exceed the Miri budget; native and cargo careful cover generated code"
    )]
    fn custom_verb_router_is_valid() {
        let code = generate_router(rules(&[
            ("Get", HttpMethod::GET, "/v1/shelves/{shelf}"),
            ("Archive", HttpMethod::POST, "/v1/shelves/{shelf}:archive"),
        ]));
        let file: syn::File = syn::parse2(code).expect("valid");
        let pretty = prettyplease::unparse(&file);
        assert!(pretty.contains("split_verb"));
        assert!(pretty.contains("\"archive\""));
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "router token rendering and syntax formatting exceed the Miri budget; native and cargo careful cover generated code"
    )]
    fn conflicting_routes_emit_a_compile_error() {
        let code = generate_router(rules(&[
            ("GetBook", HttpMethod::GET, "/v1/books/{book}"),
            ("LookupBook", HttpMethod::GET, "/v1/books/{name}"),
        ]));
        let pretty = prettyplease::unparse(&syn::parse2(code).expect("still parses with compile_error!"));
        assert!(pretty.contains("compile_error!"));
        assert!(pretty.contains("GetBook"));
        assert!(pretty.contains("LookupBook"));
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "router token rendering and syntax formatting exceed the Miri budget; native and cargo careful cover generated code"
    )]
    fn generate_router_is_standalone_and_covers_additional_bindings() {
        let rule = rules(&[("GetShelf", HttpMethod::GET, "/v1/shelves/{shelf}")])
            .pop()
            .expect("one rule was requested")
            .add_binding(Binding::new(
                HttpMethod::GET,
                PathTemplate::parse("/v1/libraries/{shelf}", Grammar::default()).expect("valid"),
            ));
        let code = generate_router([rule]).to_string();
        assert!(code.contains("GetShelf"));
        assert!(code.contains("libraries"));
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "router token rendering and syntax formatting exceed the Miri budget; native and cargo careful cover generated code"
    )]
    fn distinct_method_or_verb_or_shape_do_not_conflict() {
        let code = generate_router(rules(&[
            ("GetBook", HttpMethod::GET, "/v1/books/{book}"),
            ("UpdateBook", HttpMethod::PATCH, "/v1/books/{book}"),
            ("ArchiveBook", HttpMethod::POST, "/v1/books/{book}:archive"),
            ("PublishBook", HttpMethod::POST, "/v1/books/{book}:publish"),
            ("GetFeatured", HttpMethod::GET, "/v1/books/featured"),
        ]));
        let pretty = prettyplease::unparse(&syn::parse2(code).expect("valid"));
        assert!(!pretty.contains("compile_error!"));
    }
}
