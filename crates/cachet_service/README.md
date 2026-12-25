<div align="center">
 <img src="https://media.githubusercontent.com/media/microsoft/oxidizer/refs/heads/main/crates/cachet_service/logo.png" alt="Cachet Service Logo" width="96">

# Cachet Service

[![crate.io](https://img.shields.io/crates/v/cachet_service.svg)](https://crates.io/crates/cachet_service)
[![docs.rs](https://docs.rs/cachet_service/badge.svg)](https://docs.rs/cachet_service)
[![MSRV](https://img.shields.io/crates/msrv/cachet_service)](https://crates.io/crates/cachet_service)
[![CI](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml/badge.svg)](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml)
[![Coverage](https://codecov.io/gh/microsoft/oxidizer/graph/badge.svg?token=FCUG0EL5TI)](https://codecov.io/gh/microsoft/oxidizer)
[![License](https://img.shields.io/badge/license-MIT-blue.svg)](https://github.com/microsoft/oxidizer/blob/main/LICENSE)
<a href="https://github.com/microsoft/oxidizer"><img src="https://raw.githubusercontent.com/microsoft/oxidizer/refs/heads/main/logo.svg" alt="This crate was developed as part of the Oxidizer project" width="20"></a>

</div>

Service pattern integration for cache backends.

This crate provides [`ServiceAdapter`][__link0] to convert any `Service<CacheOperation>` into
a [`CacheTier`][__link1], enabling service middleware composition
(retry, timeout, circuit breaker) for cache storage backends.

## Overview

The adapter provides bidirectional integration:

* **Service → Cache**: Use [`ServiceAdapter`][__link2] to wrap services as cache tiers
* **Cache → Service**: The main `cachet::Cache` implements `Service<CacheOperation>`

## Quick Start

```rust
use std::future::ready;

use cachet_service::{CacheOperation, CacheResponse, ServiceAdapter};
use cachet_tier::{CacheTier, Error};
use layered::Service;

// This lookup-only stub handles reads. A real backend handles every CacheOperation variant.
struct LocalService;

impl Service<CacheOperation<String, i32>> for LocalService {
    type Out = Result<CacheResponse<i32>, Error>;

    fn execute(
        &self,
        input: CacheOperation<String, i32>,
    ) -> impl Future<Output = Self::Out> + Send {
        match input {
            CacheOperation::Get(_) => ready(Ok(CacheResponse::Get(None))),
            _ => ready(Err(Error::from_message("unsupported operation"))),
        }
    }
}

let tier = ServiceAdapter::<String, i32, _>::new(LocalService);
let value = tier.get(&"key".to_string()).await?;
assert!(value.is_none());
```

## Use Cases

* **Remote caches**: Wrap Redis, Memcached, or custom services as cache tiers
* **Middleware composition**: Add retry, timeout, or circuit breaker before caching
* **Unified abstractions**: Use the same service patterns for caching and other I/O


<hr/>
<sub>
This crate was developed as part of <a href="https://github.com/microsoft/oxidizer">The Oxidizer Project</a>. Browse this crate's <a href="https://github.com/microsoft/oxidizer/tree/main/crates/cachet_service">source code</a>.
</sub>

 [__cargo_doc2readme_dependencies_info]: ggGmYW0CYXZlMC43LjNhdIQbPTp3K12xoq0biX-aGTYyb3AbSoAMzPxstf0bSr3SkQYGI9thYvRhcoQbEKn9mlSFlMEb0v2V5GtZYb8bmhrzUogg28kbefQLn6pZZsFhZIKCbmNhY2hldF9zZXJ2aWNlZTAuNi40gmtjYWNoZXRfdGllcmUwLjYuNA
 [__link0]: https://docs.rs/cachet_service/0.6.4/cachet_service/?search=ServiceAdapter
 [__link1]: https://docs.rs/cachet_tier/0.6.4/cachet_tier/?search=CacheTier
 [__link2]: https://docs.rs/cachet_service/0.6.4/cachet_service/?search=ServiceAdapter
