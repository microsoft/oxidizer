// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![cfg_attr(docsrs, feature(doc_cfg))]

//! Service pattern integration for cache backends.
//!
//! This crate provides [`ServiceAdapter`] to convert any `Service<CacheOperation>` into
//! a [`CacheTier`](cachet_tier::CacheTier), enabling service middleware composition
//! (retry, timeout, circuit breaker) for cache storage backends.
//!
//! # Overview
//!
//! The adapter provides bidirectional integration:
//! - **Service → Cache**: Use [`ServiceAdapter`] to wrap services as cache tiers
//! - **Cache → Service**: The main `cachet::Cache` implements `Service<CacheOperation>`
//!
//! # Quick Start
//!
//! ```
//! use std::future::ready;
//!
//! use cachet_service::{CacheOperation, CacheResponse, ServiceAdapter};
//! use cachet_tier::{CacheTier, Error};
//! use layered::Service;
//!
//! struct LocalService;
//!
//! impl Service<CacheOperation<String, i32>> for LocalService {
//!     type Out = Result<CacheResponse<i32>, Error>;
//!
//!     fn execute(
//!         &self,
//!         _input: CacheOperation<String, i32>,
//!     ) -> impl Future<Output = Self::Out> + Send {
//!         ready(Ok(CacheResponse::Get(None)))
//!     }
//! }
//!
//! # fn main() -> Result<(), Error> {
//! let tier = ServiceAdapter::<String, i32, _>::new(LocalService);
//! let value = futures::executor::block_on(tier.get(&"key".to_string()))?;
//! assert!(value.is_none());
//! # Ok(())
//! # }
//! ```
//!
//! # Use Cases
//!
//! - **Remote caches**: Wrap Redis, Memcached, or custom services as cache tiers
//! - **Middleware composition**: Add retry, timeout, or circuit breaker before caching
//! - **Unified abstractions**: Use the same service patterns for caching and other I/O

mod adapter;
mod ext;
mod request;

#[doc(inline)]
pub use adapter::ServiceAdapter;
#[doc(inline)]
pub use ext::CacheServiceExt;
#[doc(inline)]
pub use request::{CacheOperation, CacheResponse, GetRequest, InsertRequest, InvalidateRequest};
