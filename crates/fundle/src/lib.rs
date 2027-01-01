// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![cfg_attr(docsrs, feature(doc_cfg))]

//! Safe compile-time dependency injection for Rust.
//!
//! Fundle is a dependency injection system for service libraries that provides compile-time
//! safety and zero-cost abstractions for managing complex dependency graphs in large
//! applications.
//!
//! # What is Dependency Injection?
//!
//! Dependency injection is an implementation technique for the Inversion of Control design pattern,
//! where objects receive their dependencies from external sources rather than creating them internally.
//! This pattern is essential for:
//!
//! - **Testability**: Replace real implementations with mocks during testing
//! - **Modularity**: Decouple components from their concrete dependencies
//! - **Configuration**: Switch implementations based on environment (dev/prod/test)
//! - **Maintainability**: Change implementations without modifying dependent code
//!
//! In large enterprise applications, components often depend on many services like databases,
//! loggers, configuration systems, external APIs, and other business logic components. Managing
//! these dependencies manually becomes unwieldy as the application grows. Dependency injection
//! is intended to help.
//!
//! # Classic Dependency Injection
//!
//! Classic dependency injection frameworks (like those found in Java/.NET) suffer from several
//! fundamental issues:
//!
//! - **Runtime Failures**. Dependencies are resolved at runtime, meaning missing or misconfigured dependencies only
//!   surface when an application starts (or worse, when specific code paths execute).
//!
//! - **Virtual Dispatch Overhead**. Traditional DI relies heavily on interfaces and virtual dispatch, introducing performance
//!   overhead for every method call.
//!
//! - **Complex Configuration**. Setting up DI containers requires extensive boilerplate and configuration that's often
//!   error-prone and hard to maintain.
//!
//! # How Fundle Works
//!
//! Fundle takes a fundamentally different approach from classic dependency injection frameworks by
//! using Rust's type system and compile-time guarantees.
//!
//! - **Compile-Time Safety**. All dependencies must be satisfied at compile time. Missing dependencies result in compilation
//!   errors, not runtime panics.
//!
//! - **Zero-Cost Abstraction**. Fundle generates code that compiles down to simple struct field accesses with no virtual
//!   dispatch. Dependencies are resolved statically, resulting in the same performance as hand-written code. And monomorphization
//!   ensures no runtime overhead.
//!
//! - **Dependency Graph Validation**. Fundle automatically validates that dependency graphs are acyclic and that all required
//!   dependencies are available when constructing each component:
//!   As applications grow to hundreds of components, Fundle's compile-time validation prevents
//!   the "integration hell" common in large codebases. New team members can't accidentally
//!   break the dependency graph.
//!
//! # Capabilities
//!
//! - **Type-safe builder pattern** - Each field must be set exactly once before building
//! - **Dependency injection** - Fields can access previously set fields during construction
//! - **Automatic `AsRef` implementations** - Generated for unique field types
//! - **Multiple setter variants** - Regular, try (fallible), async, and async-try setters
//!
//! # Quick Start
//!
//! ```rust
//! # #[derive(Clone)]
//! # pub struct Logger {}
//! # #[derive(Clone)]
//! # pub struct Config {}
//! # #[derive(Clone)]
//! # pub struct Database { }
//! # impl Logger { fn new() -> Self { Self {} } }
//! # impl Config { fn new_with_logger(logger: impl AsRef<Logger>) -> Self { Self {} } }
//! # impl Database { fn connect(url: &str, logger: impl AsRef<Logger>) -> Self { Self { } } }
//! #
//! #[fundle::bundle]
//! pub struct AppState {
//!     logger: Logger,
//!     database: Database,
//!     config: Config,
//! }
//!
//! fn main() {
//!     let app = AppState::builder()
//!         .logger(|_| Logger::new())
//!         .config(|x| Config::new_with_logger(x))
//!         .database(|x| Database::connect("postgresql://localhost", x))
//!         .build();
//! }
//! ```
//!
//! # Macro examples
//!
//! ## Bundle
//!
//! Use [`bundle`] when a type needs a compile-time dependency graph and a type-safe builder:
//!
//! ```
//! #[derive(Clone)]
//! pub struct Logger;
//! #[derive(Clone)]
//! pub struct Config;
//! #[derive(Clone)]
//! pub struct Database;
//!
//! impl Database {
//!     pub fn connect(_url: &str, _logger: impl AsRef<Logger>) -> Self {
//!         Self
//!     }
//! }
//!
//! #[fundle::bundle]
//! pub struct AppState {
//!     logger_1: Logger,
//!     logger_2: Logger,
//!     database: Database,
//! }
//!
//! # fn main() {
//! let app = AppState::builder()
//!     .logger_1(|_| Logger)
//!     .logger_2(|_| Logger)
//!     .database(|builder| {
//!         // Both fields have type Logger, so no automatic AsRef<Logger> is generated.
//!         // Select logger_1 by field name.
//!         Database::connect(
//!             "db://localhost",
//!             AppState!(select(builder) => Logger(logger_1)),
//!         )
//!     })
//!     .build();
//! let _ = app;
//! # }
//! ```
//!
//! ## Forwarding
//!
//! Use `#[forward]` to expose selected dependencies nested inside a bundle field:
//!
//! ```
//! pub mod db {
//!     #[derive(Clone)]
//!     pub struct Connection;
//! }
//!
//! #[derive(Clone)]
//! pub struct Database {
//!     connection: db::Connection,
//! }
//!
//! impl AsRef<db::Connection> for Database {
//!     fn as_ref(&self) -> &db::Connection {
//!         &self.connection
//!     }
//! }
//!
//! #[derive(Clone)]
//! pub struct Logger;
//!
//! #[fundle::bundle]
//! pub struct AppState {
//!     #[forward(db::Connection)]
//!     database: Database,
//!     logger: Logger,
//! }
//!
//! # fn main() {
//! let app = AppState::builder()
//!     .database(|_| Database {
//!         connection: db::Connection,
//!     })
//!     .logger(|_| Logger)
//!     .build();
//! let _: &db::Connection = app.as_ref();
//! # }
//! ```
//!
//! ## Dependencies
//!
//! Use [`deps`] to construct a dependency parameter object from any provider that implements
//! the required `AsRef` conversions:
//!
//! ```
//! #[derive(Clone)]
//! pub struct Config;
//! #[derive(Clone)]
//! pub struct Database;
//! #[derive(Clone)]
//! pub struct Logger;
//!
//! #[fundle::bundle]
//! pub struct Dependencies {
//!     logger: Logger,
//!     database: Database,
//!     config: Config,
//! }
//!
//! #[fundle::deps]
//! pub struct ServiceDeps {
//!     logger: Logger,
//!     database: Database,
//!     config: Config,
//! }
//!
//! # fn main() {
//! let dependencies = Dependencies::builder()
//!     .logger(|_| Logger)
//!     .database(|_| Database)
//!     .config(|_| Config)
//!     .build();
//! let _service_deps = ServiceDeps::from(&dependencies);
//! # }
//! ```
//!
//! ## Newtypes
//!
//! Use [`newtype`] to distinguish multiple dependencies with the same underlying type:
//!
//! ```
//! #[derive(Clone)]
//! pub struct Logger;
//!
//! #[fundle::newtype]
//! pub struct DatabaseLogger(Logger);
//! #[fundle::newtype]
//! pub struct FileLogger(Logger);
//!
//! #[fundle::deps]
//! pub struct ServiceDeps {
//!     database_logger: DatabaseLogger,
//!     file_logger: FileLogger,
//! }
//! ```
//!
//! # Name Origin
//!
//! The name `fundle::bundle` comes from the "Take Your Daughter to Work Day" episode of the American version of The Office.

#![doc(html_logo_url = "https://media.githubusercontent.com/media/microsoft/oxidizer/refs/heads/main/crates/fundle/logo.png")]
#![doc(html_favicon_url = "https://media.githubusercontent.com/media/microsoft/oxidizer/refs/heads/main/crates/fundle/favicon.ico")]

#[doc(hidden)]
pub mod exports;

/// Define a bundle with a type-safe dependency-injection builder.
///
/// ```
/// #[derive(Clone)]
/// pub struct Value(u8);
///
/// #[fundle::bundle]
/// pub struct Services {
///     value: Value,
/// }
///
/// # fn main() {
/// let services = Services::builder().value(|_| Value(7)).build();
/// let value: &Value = services.as_ref();
/// assert_eq!(value.0, 7);
/// # }
/// ```
pub use fundle_macros::bundle;
/// Define a dependency object built from a source that provides each dependency.
///
/// ```
/// #[fundle::deps]
/// struct Dependencies {
///     value: String,
/// }
///
/// let dependencies = Dependencies::from(Box::new(String::from("ready")));
/// assert_eq!(dependencies.value, "ready");
/// ```
pub use fundle_macros::deps;
/// Wrap one dependency value in a distinct newtype.
///
/// ```
/// #[fundle::newtype]
/// struct Name(String);
///
/// let name = Name::from(Box::new(String::from("fundle")));
/// assert_eq!(&*name, "fundle");
/// ```
pub use fundle_macros::newtype;

// Internal helpers. These are used for type state pattern used by the `bundle` macro.
// Specifically, if you do
//
// ```rust
// #[fundle::bundle]
// struct AppState {
//     logger: Logger,
//     config: Config,
// }
// ```
// It will generate an `AppStateBuilder<RW, LOGGER, CONFIG>` and then use `Set` and `NotSet`
// as marker types to govern when `AsRef` and various helpers are implemented. `Read` and `Write`
// are used to control whether the builder is read-only mode, or when setting.

#[doc(hidden)]
#[derive(Debug)]
pub struct Set;

#[doc(hidden)]
#[derive(Debug)]
pub struct NotSet;

#[doc(hidden)]
#[derive(Debug)]
pub struct Read;

#[doc(hidden)]
#[derive(Debug)]
pub struct Write;

#[doc(hidden)]
pub trait Reader {
    type Writer;
}

#[doc(hidden)]
pub trait Writer {
    type Reader;
}
