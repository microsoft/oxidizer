// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Builder methods for serialization of cache Key and Value.

use std::alloc::Allocator;
use std::hash::Hash;

use bytesbuf::BytesView;
use bytesbuf::alloc::BufferAllocator;
use serde::Serialize;
use serde::de::DeserializeOwned;

use super::transform::TransformBuilder;
use crate::serialize::codec::{PostcardCodec, PostcardEncoder};
use crate::{CacheBuilder, CacheTier, CacheTierBuilder, FallbackBuilder};

impl<K, V, CT> CacheBuilder<K, V, CT>
where
    K: Clone + Hash + Eq + Send + Sync + 'static,
    V: Clone + Send + Sync + 'static,
    CT: CacheTier<K, V> + Send + Sync + 'static,
{
    /// Applies a serialization boundary that converts keys and values to [`BytesView`](bytesbuf::BytesView)
    /// using the global allocator.
    ///
    /// # Examples
    ///
    /// ```
    /// use cachet::Cache;
    /// use tick::Clock;
    ///
    /// # #[cfg(not(all(feature = "memory", feature = "serialize")))]
    /// # fn main() {}
    /// # #[cfg(all(feature = "memory", feature = "serialize"))]
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// let clock = Clock::new_tokio();
    /// let remote = Cache::builder::<bytesbuf::BytesView, bytesbuf::BytesView>(clock.clone()).memory();
    ///
    /// let cache = Cache::builder::<String, String>(clock)
    ///     .memory()
    ///     .serialize()
    ///     .fallback(remote)
    ///     .build();
    /// # }
    /// ```
    #[must_use]
    pub fn serialize(self) -> TransformBuilder<K, V, BytesView, BytesView, Self>
    where
        K: Serialize,
        V: Serialize + DeserializeOwned,
    {
        self.serialize_in(BufferAllocator::global())
    }

    /// Applies a serialization boundary that allocates serialized buffers from `allocator`.
    #[must_use]
    pub fn serialize_in<A: Allocator + Send + Sync + 'static>(self, allocator: A) -> TransformBuilder<K, V, BytesView, BytesView, Self>
    where
        K: Serialize,
        V: Serialize + DeserializeOwned,
    {
        let alloc = BufferAllocator::new(allocator);
        self.transform(PostcardEncoder::new(alloc.clone()), PostcardCodec::new(alloc))
    }
}

impl<K, V, PB, FB> FallbackBuilder<K, V, PB, FB>
where
    K: Clone + Hash + Eq + Send + Sync + 'static,
    V: Clone + Send + Sync + 'static,
    PB: CacheTierBuilder<K, V>,
    FB: CacheTierBuilder<K, V>,
{
    /// Applies a serialization boundary on a fallback builder using the global allocator.
    #[must_use]
    pub fn serialize(self) -> TransformBuilder<K, V, BytesView, BytesView, Self>
    where
        K: Serialize,
        V: Serialize + DeserializeOwned,
    {
        self.serialize_in(BufferAllocator::global())
    }

    /// Applies a serialization boundary on a fallback builder allocating from `allocator`.
    #[must_use]
    pub fn serialize_in<A: Allocator + Send + Sync + 'static>(self, allocator: A) -> TransformBuilder<K, V, BytesView, BytesView, Self>
    where
        K: Serialize,
        V: Serialize + DeserializeOwned,
    {
        let alloc = BufferAllocator::new(allocator);
        self.transform(PostcardEncoder::new(alloc.clone()), PostcardCodec::new(alloc))
    }
}
