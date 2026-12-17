// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![cfg_attr(docsrs, feature(doc_cfg))]

//! Procedural macros for [`routerama`](https://docs.rs/routerama).
//!
//! Import these macros through the [`routerama`](https://docs.rs/routerama)
//! facade crate rather than depending on `routerama_macros` directly:
//!
//! - `routerama::resolver` — generates route resolvers for path enums
//!   ([checked examples](https://docs.rs/routerama/latest/routerama/attr.resolver.html)).
//! - `routerama::query::FromQuery` and `routerama::query::ToQuery` — derive
//!   query-string decoding and encoding when the `query` feature is enabled
//!   ([checked examples](https://docs.rs/routerama/latest/routerama/query/index.html)).

use proc_macro::TokenStream;

/// Derives direct query-string decoding for a named-field struct.
///
/// Fields may be scalar values, [`Option`] values, or [`Vec`] values. String
/// fields may be owned or may borrow from the input through one of the struct's
/// lifetime parameters. Other scalar values are decoded through
/// [`core::str::FromStr`]. Each query parameter may appear in any order.
///
/// # Helper attributes
///
/// `FromQuery` recognizes the following `#[query(...)]` container attributes:
///
/// - `rename_all = "..."` renames fields using `camelCase`, `snake_case`,
///   `kebab-case`, or `SCREAMING_SNAKE_CASE`.
/// - `deny_unknown_fields` rejects parameters that are not recognized by this
///   type or one of its flattened fields.
///
/// It recognizes these field attributes:
///
/// - `rename = "name"` changes the parameter's canonical name.
/// - `alias = "name"` accepts an additional name while decoding. The attribute
///   may be repeated.
/// - `default` uses [`Default::default`] when a scalar parameter is absent. It
///   is also accepted on [`Option`] and [`Vec`] fields, whose ordinary missing
///   values are already `None` and an empty vector.
/// - `flatten` delegates unmatched parameters to another `FromQuery` type.
/// - `skip` ignores the field and initializes it with [`Default::default`].
///
/// `Option<T>` fields are absent when their parameter is missing. Scalar and
/// optional fields reject duplicate parameters. [`Vec`] fields preserve values
/// in query-string order.
///
/// A struct may have type parameters, const parameters, and multiple
/// lifetimes. All fields that borrow query data must use the same lifetime;
/// unrelated lifetimes are unrestricted.
///
/// Compatible `serde` attributes - `rename`, `rename_all`, `alias`, `default`,
/// `flatten`, `skip`, and `deny_unknown_fields` - are also honored. If both
/// attribute sets specify a rename, their values must agree.
///
/// `deny_unknown_fields` from either the `query` or compatible `serde`
/// spelling on a flattened descendant enables strictness for the outer query
/// type. An unclaimed parameter is rejected only after the outer type's direct
/// and flattened fields have had a chance to claim it.
///
/// # Example
///
/// See the [`routerama` query parsing example](https://docs.rs/routerama/latest/routerama/query/).
///
/// [`Default::default`]: core::default::Default::default
/// [`Option`]: core::option::Option
/// [`Vec`]: std::vec::Vec
///
/// The obsolete `repeated` marker is rejected because [`Vec`] alone expresses
/// repeated parameters:
///
/// See the [`routerama` query documentation](https://docs.rs/routerama/latest/routerama/query/)
/// for the rejected form.
///
/// Borrowing through distinct query lifetimes is rejected:
///
/// The same page also shows why borrowed fields cannot use distinct query lifetimes.
#[proc_macro_derive(FromQuery, attributes(query, serde))]
pub fn derive_from_query(input: TokenStream) -> TokenStream {
    routerama_build::macro_impl::derive_from_query(input.into()).into()
}

/// Derives direct query-string encoding for a named-field struct.
///
/// Fields are written in declaration order. Scalar values use
/// [`core::fmt::Display`], [`Option::None`] values are omitted, and [`Vec`]
/// values produce one parameter per element. Flattened fields write their
/// parameters at the flattened field's position.
///
/// # Helper attributes
///
/// `ToQuery` recognizes the following `#[query(...)]` container attribute:
///
/// - `rename_all = "..."` renames fields using `camelCase`, `snake_case`,
///   `kebab-case`, or `SCREAMING_SNAKE_CASE`.
///
/// It recognizes these field attributes:
///
/// - `rename = "name"` changes the emitted parameter name.
/// - `alias = "name"` declares a decoding alias. Encoding always emits the
///   canonical field name, but aliases still count as claimed parameter names
///   during schema ambiguity validation across direct and flattened fields.
/// - `default` is accepted for symmetry with `FromQuery` and does not suppress
///   the encoded value.
/// - `flatten` writes the fields of another `ToQuery` value. If any canonical
///   output parameter name is claimed (as a canonical name or decoding alias)
///   by another field across a flatten boundary, encoding fails with
///   `ErrorKind::AmbiguousParameter` before writing any output, even when an
///   involved field emits nothing (for example `None` or an empty `Vec`).
///   Overlap strictly between decoding aliases of distinct canonical names does
///   not cause this encoding error.
/// - `skip` omits the field.
///
/// `deny_unknown_fields` is accepted as a container attribute for types that
/// derive both query traits, but it affects decoding only.
///
/// Compatible `serde` attributes - `rename`, `rename_all`, `alias`, `default`,
/// `flatten`, `skip`, and `deny_unknown_fields` - are also honored. If both
/// attribute sets specify a rename, their values must agree.
///
/// # Example
///
/// See the [`routerama` query encoding example](https://docs.rs/routerama/latest/routerama/query/).
///
/// [`Option::None`]: core::option::Option::None
/// [`Vec`]: std::vec::Vec
#[proc_macro_derive(ToQuery, attributes(query, serde))]
pub fn derive_to_query(input: TokenStream) -> TokenStream {
    routerama_build::macro_impl::derive_to_query(input.into()).into()
}

/// Generates a [`routerama`](https://docs.rs/routerama) resolver for a route
/// `enum` containing static routes, dynamic routes, or both.
///
/// Apply `#[resolver]` to an `enum`, or use
/// `#[resolver(name = ApiResolver)]` to name its generated resolver type
/// explicitly. Annotate each *static* variant with `#[route(METHOD, "path")]`
/// (or use a string method such as `"M-SEARCH"`); leave each *dynamic* variant
/// unannotated. By default, an enum named `Api` generates `ApiResolver`. A
/// static-only enum gets an infallible `resolver` constructor and no builder
/// type. An enum with dynamic variants gets an `ApiResolverBuilder`; an
/// explicitly named `ApiResolver` similarly gets `ApiResolverBuilder`.
/// Resolution returns the declared route through `Result`, with failures
/// represented by `routerama::ResolveError`. See the
/// [`routerama`](https://docs.rs/routerama) crate documentation for the full
/// model.
#[proc_macro_attribute]
pub fn resolver(attr: TokenStream, item: TokenStream) -> TokenStream {
    routerama_build::macro_impl::resolver(attr.into(), item.into()).into()
}
