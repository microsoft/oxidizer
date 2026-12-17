// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![cfg_attr(docsrs, feature(doc_cfg))]
#![cfg_attr(coverage_nightly, feature(coverage_attribute))]

//! Macros to support the [`fundle`](https://docs.rs/fundle) crate.
//!
//! # Macros
//!
//! ## `#[bundle]`
//!
//! Transforms structs into type-safe builders with dependency injection support.
//!
//! See the [`fundle` bundle example](https://docs.rs/fundle/latest/fundle/#bundle)
//! for a runnable consumer example.
//!
//! Generates builder methods and a select macro for dependency access.
//!
//! ## `#[deps]`
//!
//! Creates dependency parameter structs with automatic `From<T>` implementations.
//!
//! See the [`fundle` dependency example](https://docs.rs/fundle/latest/fundle/#dependencies)
//! for a runnable consumer example.
//!
//! Generates `From<T>` where `T: AsRef<Logger> + AsRef<Database>`.
//!
//! ## `#[newtype]`
//!
//! Creates newtype wrappers with automatic trait implementations.
//!
//! See the [`fundle` newtype example](https://docs.rs/fundle/latest/fundle/#newtypes)
//! for a runnable consumer example.
//!
//! Generates `Clone`, `From<T: AsRef<Logger>>`, `Deref`, and `DerefMut`.

#![doc(html_logo_url = "https://media.githubusercontent.com/media/microsoft/oxidizer/refs/heads/main/crates/fundle_macros/logo.png")]
#![doc(html_favicon_url = "https://media.githubusercontent.com/media/microsoft/oxidizer/refs/heads/main/crates/fundle_macros/favicon.ico")]

use proc_macro::TokenStream;

/// Define an 'export' DI container.
///
/// The `bundle` macro transforms a struct into a builder pattern where each field must be
/// explicitly provided before the struct can be built. It provides type-state tracking to
/// ensure all required fields are set at compile time.
///
/// # Generated Methods
///
/// For each field `foo` of type `T`, the following methods are generated:
/// - `foo(|builder| -> T)` - Set the field using a closure
/// - `foo_async(|builder| async -> T)` - Async setter
/// - `foo_try(|builder| -> Result<T, E>)` - Fallible setter
/// - `foo_try_async(|builder| async -> Result<T, E>)` - Async fallible setter
///
/// # Select Macro
///
/// Inside setter closures, use the generated `StructName!(select(builder) => Type(field), ...)`
/// macro to access previously set fields by type.
///
/// # Example
///
/// See the [`fundle` bundle example](https://docs.rs/fundle/latest/fundle/#bundle).
///
/// # Forward Attribute
///
/// Use `#[forward]` on fields to forward their `AsRef` implementations to the main struct:
///
/// See the [`fundle` forwarding example](https://docs.rs/fundle/latest/fundle/#forwarding)
/// for a complete consumer.
#[proc_macro_attribute]
#[cfg_attr(coverage_nightly, coverage(off))]
pub fn bundle(attr: TokenStream, item: TokenStream) -> TokenStream {
    fundle_macros_impl::bundle(attr.into(), item.into())
        .unwrap_or_else(|e| e.to_compile_error())
        .into()
}

/// Define 'import' DI dependencies.
///
/// The `deps` macro generates a struct that can be automatically constructed from any type
/// that implements `AsRef<FieldType>` for each of the struct's field types. This is useful
/// for creating dependency parameter objects that can be constructed from builder states
/// or other aggregate types.
///
/// # Example
///
/// See the [`fundle` dependency example](https://docs.rs/fundle/latest/fundle/#dependencies).
/// # Generated Implementation
///
/// For a struct with fields of types `T1`, `T2`, etc., generates:
/// ```text
/// impl<T> From<T> for ServiceDeps where T: AsRef<T1> + AsRef<T2> + ...
/// {
///     fn from(value: T) -> Self {
///         Self {
///             field1: value.as_ref().clone(),
///             field2: value.as_ref().clone(),
///             // ...
///         }
///     }
/// }
/// ```
///
/// # Requirements
///
/// - All field types must implement `Clone`
/// - The source type must implement `AsRef<T>` for each field type
/// - Only works with structs that have named fields
#[proc_macro_attribute]
#[cfg_attr(coverage_nightly, coverage(off))]
pub fn deps(attr: TokenStream, item: TokenStream) -> TokenStream {
    fundle_macros_impl::deps(attr.into(), item.into())
        .unwrap_or_else(|e| e.to_compile_error())
        .into()
}

/// Newtype wrappers to resolve multiple import dependencies.
///
/// The `newtype` macro transforms a tuple struct with a single field into a newtype with
/// automatic implementations for common traits. This is useful for creating type-safe
/// wrappers around existing types while maintaining easy conversion and access patterns.
///
/// # Example
///
/// See the [`fundle` newtype example](https://docs.rs/fundle/latest/fundle/#newtypes).
/// # Generated Implementations
///
/// For a newtype `Wrapper(Inner)`, the following traits are automatically implemented:
/// - `Clone` - Derived automatically
/// - `From<T>` where `T: AsRef<Inner>` - Convert from any type that can be referenced as Inner
/// - `Deref` and `DerefMut` - Direct access to the wrapped value's methods
///
/// # Requirements
///
/// - Must be applied to tuple structs with exactly one field
/// - The inner type must implement `Clone` (for the From implementation)
/// - Only works with tuple struct syntax: `struct Wrapper(Inner);`
///
/// # Conversion Flexibility
///
/// The `From<T> where T: AsRef<Inner>` implementation allows conversion from:
/// - The inner type directly: `Inner -> Wrapper`
/// - References to the inner type: `&Inner -> Wrapper` (cloned)
/// - Any other type that implements `AsRef<Inner>`
#[proc_macro_attribute]
#[cfg_attr(coverage_nightly, coverage(off))]
pub fn newtype(attr: TokenStream, item: TokenStream) -> TokenStream {
    fundle_macros_impl::newtype(attr.into(), item.into())
        .unwrap_or_else(|e| e.to_compile_error())
        .into()
}
