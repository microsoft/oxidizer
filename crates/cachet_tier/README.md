<div align="center">
 <img src="https://media.githubusercontent.com/media/microsoft/oxidizer/refs/heads/main/crates/cachet_tier/logo.png" alt="Cachet Tier Logo" width="96">

# Cachet Tier

[![crate.io](https://img.shields.io/crates/v/cachet_tier.svg)](https://crates.io/crates/cachet_tier)
[![docs.rs](https://docs.rs/cachet_tier/badge.svg)](https://docs.rs/cachet_tier)
[![MSRV](https://img.shields.io/crates/msrv/cachet_tier)](https://crates.io/crates/cachet_tier)
[![CI](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml/badge.svg)](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml)
[![Coverage](https://codecov.io/gh/microsoft/oxidizer/graph/badge.svg?token=FCUG0EL5TI)](https://codecov.io/gh/microsoft/oxidizer)
[![License](https://img.shields.io/badge/license-MIT-blue.svg)](https://github.com/microsoft/oxidizer/blob/main/LICENSE)
<a href="https://github.com/microsoft/oxidizer"><img src="https://raw.githubusercontent.com/microsoft/oxidizer/refs/heads/main/logo.svg" alt="This crate was developed as part of the Oxidizer project" width="20"></a>

</div>

Core cache tier abstractions for building cache backends.

This crate defines the [`CacheTier`][__link0] trait that all cache implementations must satisfy,
along with [`CacheEntry`][__link1] for storing values with metadata and [`Error`][__link2] types for
fallible operations.

## Overview

The cache tier abstraction separates storage concerns from caching features. Implement
[`CacheTier`][__link3] for your storage backend, then use `cachet` to add telemetry, TTL,
multi-tier fallback, and other features on top.

## Implementing a Cache Tier

Implement all required methods of [`CacheTier`][__link4]:

```rust
use std::collections::HashMap;
use std::sync::RwLock;

use cachet_tier::{CacheEntry, CacheTier, Error, InsertOutcome};

struct SimpleCache<K, V>(RwLock<HashMap<K, CacheEntry<V>>>);

impl<K, V> CacheTier<K, V> for SimpleCache<K, V>
where
    K: Clone + Eq + std::hash::Hash + Send + Sync,
    V: Clone + Send + Sync,
{
    async fn get(&self, key: &K) -> Result<Option<CacheEntry<V>>, Error> {
        Ok(self.0.read().unwrap().get(key).cloned())
    }

    async fn insert(&self, key: K, entry: CacheEntry<V>) -> Result<InsertOutcome, Error> {
        self.0.write().unwrap().insert(key.clone(), entry);
        Ok(InsertOutcome::Accepted)
    }

    async fn invalidate(&self, key: &K) -> Result<(), Error> {
        self.0.write().unwrap().remove(key);
        Ok(())
    }

    async fn clear(&self) -> Result<(), Error> {
        self.0.write().unwrap().clear();
        Ok(())
    }
}
```

## Dynamic Dispatch

[`DynamicCache`][__link5] wraps any `CacheTier` in a type-erased container. This is useful
for multi-tier caches with heterogeneous storage backends.


<hr/>
<sub>
This crate was developed as part of <a href="https://github.com/microsoft/oxidizer">The Oxidizer Project</a>. Browse this crate's <a href="https://github.com/microsoft/oxidizer/tree/main/crates/cachet_tier">source code</a>.
</sub>

 [__cargo_doc2readme_dependencies_info]: ggGmYW0CYXZlMC43LjNhdIQb8bF3UKsX8aobYl52SBWntesbTwFgtHUrOdgbtQ14xc3JbPJhYvRhcoQbkK3ZIh7H21Qb8RI07wzt6w4b6hwplYQCIE0bNBusZa2PFF9hZIGCa2NhY2hldF90aWVyZTAuNi4y
 [__link0]: https://docs.rs/cachet_tier/0.6.2/cachet_tier/?search=CacheTier
 [__link1]: https://docs.rs/cachet_tier/0.6.2/cachet_tier/?search=CacheEntry
 [__link2]: https://docs.rs/cachet_tier/0.6.2/cachet_tier/?search=Error
 [__link3]: https://docs.rs/cachet_tier/0.6.2/cachet_tier/?search=CacheTier
 [__link4]: https://docs.rs/cachet_tier/0.6.2/cachet_tier/?search=CacheTier
 [__link5]: https://docs.rs/cachet_tier/0.6.2/cachet_tier/?search=DynamicCache
