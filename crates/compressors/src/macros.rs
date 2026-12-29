// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! The macros that generate each format module's public surface.
//!
//! Every format exposes the same types and functions, differing only in which engine they drive and
//! in their documentation. Generation applies each contract change to all formats. It also keeps
//! separate concrete types, which preserve the
//! compile-time distinction between, say, a gzip and a brotli compressor.
//!
//! # What a format module exposes
//!
//! A `Compressor` is reached through its builder and driven through
//! [`Compression`][crate::core::Compression]. It has no inherent
//! methods of its own. That is what lets code be written once against the trait and used with
//! any format, including the runtime-format `Compressor` the `format` module provides.
//!
//! # Format-specific settings
//!
//! The builders themselves are shared: [`CompressorBuilder`][crate::CompressorBuilder] and
//! [`DecompressorBuilder`][crate::DecompressorBuilder] carry every setting that means the same
//! thing in every format. What differs is the type parameter, which names the format and carries
//! the settings for that format. These include brotli quality, window, and content mode, and zstd
//! native levels and decompressor window limit. A format with no extra settings uses a unit struct.
//!
//! Each format's module owns that type, the setters that populate it, and the `build` method that
//! consumes it, so nothing outside the module has to know which formats a build enabled.
//!
//! # Fallible builds
//!
//! Most engines take their configuration without validating it, so their builders cannot fail.
//! zstd's native library validates compressor and decompressor settings as it applies them. These
//! builds return a [`BuildError`][crate::BuildError]. Each format declares whether its builds are
//! fallible and gets the matching signatures.

/// Generates one format's compressor builds and its whole-buffer `compress`.
///
/// The leading token selects whether the engine can reject its configuration.
macro_rules! define_compressor_build {
    (infallible, $name:literal, $format:ty, $build_method:ident, $new_compressor:expr) => {
        impl Compressor {
            #[doc = concat!("Creates a ", $name, " compressor at [`Level::DEFAULT`][crate::Level::DEFAULT].")]
            #[must_use]
            #[inline]
            pub fn new(resources: &$crate::Resources) -> Self {
                Self::builder().build(resources)
            }
        }

        impl $crate::CompressorBuilder<$format> {
            /// Builds the compressor, drawing its memory and engine state from `resources`.
            #[must_use]
            #[inline]
            pub fn build(self, resources: &$crate::Resources) -> Compressor {
                Compressor {
                    pump: Pump::new(resources.allocator().clone(), self.resolved_chunk_size(resources)),
                    codec: $new_compressor(self.level, &self.format, resources.pool().clone()),
                }
            }
        }

        impl $crate::CompressorBuilder<()> {
            #[doc = concat!("Builds a ", $name, " compressor from the format-independent settings.")]
            ///
            /// Everything this builder carries means the same thing in every format, so committing
            /// to one here rather than up front costs nothing.
            #[must_use]
            pub fn $build_method(self, resources: &$crate::Resources) -> Compressor {
                self.specialize(<$format>::new()).build(resources)
            }
        }

        #[doc = concat!("Compresses a complete byte sequence into ", $name, ".")]
        ///
        /// Uses [`Level::DEFAULT`][crate::Level::DEFAULT], and recycles engine state through
        /// `resources`. Use [`Resources::with_pool_capacity(0)`][crate::Resources::with_pool_capacity] to
        /// disable recycling. Use [`Compressor`] for data that arrives incrementally. This
        /// convenience buffers the entire result before returning.
        ///
        /// # Errors
        ///
        /// Returns an error if the underlying compression engine fails.
        pub fn compress(input: impl $crate::InputData, resources: &$crate::Resources) -> Result<BytesView> {
            let input = $crate::InputData::into_view(input, resources);

            $crate::compress(input, Compressor::new(resources))
        }
    };
    (fallible, $name:literal, $format:ty, $build_method:ident, $new_compressor:expr) => {
        impl Compressor {
            #[doc = concat!("Creates a ", $name, " compressor at [`Level::DEFAULT`][crate::Level::DEFAULT].")]
            ///
            /// # Panics
            ///
            /// Never in practice: the default settings are inside the ranges the engine accepts, so
            /// it has nothing to reject. Build through [`Compressor::builder`] to handle a
            /// rejection of settings that are not the defaults.
            #[must_use]
            #[inline]
            pub fn new(resources: &$crate::Resources) -> Self {
                Self::builder()
                    .build(resources)
                    .expect("the default settings are inside the engine's own ranges, so it cannot reject them")
            }
        }

        impl $crate::CompressorBuilder<$format> {
            /// Builds the compressor, drawing its memory and engine state from `resources`.
            ///
            /// # Errors
            ///
            /// Returns a [`BuildError`][crate::BuildError] if the engine rejects the configuration.
            #[inline]
            pub fn build(self, resources: &$crate::Resources) -> ::core::result::Result<Compressor, $crate::BuildError> {
                Ok(Compressor {
                    pump: Pump::new(resources.allocator().clone(), self.resolved_chunk_size(resources)),
                    codec: $new_compressor(self.level, &self.format, resources.pool().clone())?,
                })
            }
        }

        impl $crate::CompressorBuilder<()> {
            #[doc = concat!("Builds a ", $name, " compressor from the format-independent settings.")]
            ///
            /// Everything this builder carries means the same thing in every format, so committing
            /// to one here rather than up front costs nothing.
            ///
            /// # Errors
            ///
            /// Returns a [`BuildError`][crate::BuildError] if the engine rejects the configuration.
            pub fn $build_method(self, resources: &$crate::Resources) -> ::core::result::Result<Compressor, $crate::BuildError> {
                self.specialize(<$format>::new()).build(resources)
            }
        }

        #[doc = concat!("Compresses a complete byte sequence into ", $name, ".")]
        ///
        /// Uses [`Level::DEFAULT`][crate::Level::DEFAULT], and recycles engine state through
        /// `resources`. Use [`Resources::with_pool_capacity(0)`][crate::Resources::with_pool_capacity] to
        /// disable recycling. Use [`Compressor`] for data that arrives incrementally. This
        /// convenience buffers the entire result before returning.
        ///
        /// # Errors
        ///
        /// Returns an error if the engine rejects the default configuration, or if compression
        /// itself fails.
        pub fn compress(input: impl $crate::InputData, resources: &$crate::Resources) -> Result<BytesView> {
            let input = $crate::InputData::into_view(input, resources);
            // Built through the fallible path rather than `Compressor::new`, which panics on a
            // rejection. This function already returns `Result`, so a caller does not have to
            // catch a panic for something it can be told about.
            let compressor = Compressor::builder().build(resources)?;

            $crate::compress(input, compressor)
        }
    };
}

/// Generates one format's decompressor builds, its `decompress` and its `decompress_with_limits`.
macro_rules! define_decompressor_build {
    (
        infallible,
        $name:literal,
        $format:ty,
        $build_method:ident,
        $new_decompressor:expr,
        $default_limits:expr,
        $multi_stream_default:expr
    ) => {
        impl Decompressor {
            #[doc = concat!("Creates a ", $name, " decompressor with this format's default bounds.")]
            #[must_use]
            #[inline]
            pub fn new(resources: &$crate::Resources) -> Self {
                Self::builder().build(resources)
            }
        }

        impl $crate::DecompressorBuilder<$format> {
            /// Builds the decompressor, drawing its memory and engine state from `resources`.
            #[must_use]
            #[inline]
            pub fn build(self, resources: &$crate::Resources) -> Decompressor {
                Decompressor {
                    pump: Pump::new(resources.allocator().clone(), self.resolved_chunk_size(resources))
                        .with_buffered_fallbacks(self.limits.buffered_fallbacks()),
                    codec: $new_decompressor(
                        self.limits.resolve($default_limits),
                        self.multi_stream.unwrap_or($multi_stream_default),
                        self.trailing_data,
                        &self.format,
                        resources.pool().clone(),
                    ),
                }
            }
        }

        impl $crate::DecompressorBuilder<()> {
            #[doc = concat!("Builds a ", $name, " decompressor from the format-independent settings.")]
            ///
            /// Everything this builder carries means the same thing in every format, so committing
            /// to one here rather than up front costs nothing. Bounds left unset, and a
            /// multi-stream policy left unset, keep this format's own defaults.
            #[must_use]
            pub fn $build_method(self, resources: &$crate::Resources) -> Decompressor {
                self.specialize(<$format>::new()).build(resources)
            }
        }

        #[doc = concat!("Decompresses a complete ", $name, " stream that is already in memory.")]
        ///
        /// Applies this format's default bounds and recycles engine state through `resources`. Pass
        /// [`Resources::with_pool_capacity(0)`][crate::Resources::with_pool_capacity] to recycle
        /// nothing. Prefer [`Decompressor`] for data that arrives incrementally. This function
        /// buffers the complete result before returning.
        ///
        /// # Errors
        ///
        /// Returns an error if the data is malformed or truncated. It also returns an error if the
        /// data exceeds the applicable bounds. These bounds include the format ratio and the shared
        /// output and stream caps in [`DecompressorLimits`][crate::DecompressorLimits]. Use
        /// `decompress_with_limits` to select different bounds.
        pub fn decompress(input: impl $crate::InputData, resources: &$crate::Resources) -> Result<BytesView> {
            let input = $crate::InputData::into_view(input, resources);

            // This convenience accumulates the whole result, so it is the caller's memory that a
            // bomb can exhaust. Incremental decompressors return each chunk directly and have no
            // fallback cap. A total-output bound can stop long streams that
            // never buffer more than one chunk.
            $crate::decompress(
                input,
                Decompressor::builder()
                    .limits($crate::DecompressorLimits::new().for_buffered_output())
                    .build(resources),
            )
        }

        #[doc = concat!("Decompresses a complete ", $name, " stream with explicit limits.")]
        ///
        /// This is the convenient path for untrusted in-memory input.
        ///
        /// # Errors
        ///
        /// Returns an error if the data is malformed, truncated, or exceeds `limits`. Bounds left unset
        /// on `limits` still receive this convenience's buffering caps.
        pub fn decompress_with_limits(
            input: impl $crate::InputData,
            resources: &$crate::Resources,
            limits: DecompressorLimits,
        ) -> Result<BytesView> {
            let input = $crate::InputData::into_view(input, resources);

            $crate::decompress(
                input,
                Decompressor::builder().limits(limits.for_buffered_output()).build(resources),
            )
        }
    };
    (
        fallible,
        $name:literal,
        $format:ty,
        $build_method:ident,
        $new_decompressor:expr,
        $default_limits:expr,
        $multi_stream_default:expr
    ) => {
        impl Decompressor {
            #[doc = concat!("Creates a ", $name, " decompressor with this format's default bounds.")]
            ///
            /// # Panics
            ///
            /// Never in practice: the default settings are inside the ranges the engine accepts, so
            /// it has nothing to reject. Build through [`Decompressor::builder`] to handle a
            /// rejection of settings that are not the defaults.
            #[must_use]
            #[inline]
            pub fn new(resources: &$crate::Resources) -> Self {
                Self::builder()
                    .build(resources)
                    .expect("the default settings are inside the engine's own ranges, so it cannot reject them")
            }
        }

        impl $crate::DecompressorBuilder<$format> {
            /// Builds the decompressor, drawing its memory and engine state from `resources`.
            ///
            /// # Errors
            ///
            /// Returns a [`BuildError`][crate::BuildError] if the engine rejects the configuration.
            #[inline]
            pub fn build(self, resources: &$crate::Resources) -> ::core::result::Result<Decompressor, $crate::BuildError> {
                Ok(Decompressor {
                    pump: Pump::new(resources.allocator().clone(), self.resolved_chunk_size(resources))
                        .with_buffered_fallbacks(self.limits.buffered_fallbacks()),
                    codec: $new_decompressor(
                        self.limits.resolve($default_limits),
                        self.multi_stream.unwrap_or($multi_stream_default),
                        self.trailing_data,
                        &self.format,
                        resources.pool().clone(),
                    )?,
                })
            }
        }

        impl $crate::DecompressorBuilder<()> {
            #[doc = concat!("Builds a ", $name, " decompressor from the format-independent settings.")]
            ///
            /// Everything this builder carries means the same thing in every format, so committing
            /// to one here rather than up front costs nothing. Bounds left unset, and a
            /// multi-stream policy left unset, keep this format's own defaults.
            ///
            /// # Errors
            ///
            /// Returns a [`BuildError`][crate::BuildError] if the engine rejects the configuration.
            pub fn $build_method(self, resources: &$crate::Resources) -> ::core::result::Result<Decompressor, $crate::BuildError> {
                self.specialize(<$format>::new()).build(resources)
            }
        }

        #[doc = concat!("Decompresses a complete ", $name, " stream that is already in memory.")]
        ///
        /// Applies this format's default bounds and recycles engine state through `resources`. Pass
        /// [`Resources::with_pool_capacity(0)`][crate::Resources::with_pool_capacity] to recycle nothing. Prefer [`Decompressor`]
        /// for data that arrives incrementally. This function buffers the complete result before
        /// returning.
        ///
        /// # Errors
        ///
        /// Returns an error if the decompressor cannot be built, or if the data is malformed,
        /// truncated, or exceeds the bounds this convenience applies: the format's own ratio, plus
        /// the shared output and stream caps that [`DecompressorLimits`][crate::DecompressorLimits]
        /// documents, because it buffers the whole result. Use `decompress_with_limits` to choose
        /// your own.
        pub fn decompress(input: impl $crate::InputData, resources: &$crate::Resources) -> Result<BytesView> {
            let input = $crate::InputData::into_view(input, resources);

            // This convenience accumulates the whole result, so it is the caller's memory that a
            // bomb can exhaust. Incremental decompressors return each chunk directly and have no
            // fallback cap. A total-output bound can stop long streams that
            // never buffer more than one chunk.
            $crate::decompress(
                input,
                Decompressor::builder()
                    .limits($crate::DecompressorLimits::new().for_buffered_output())
                    .build(resources)?,
            )
        }

        #[doc = concat!("Decompresses a complete ", $name, " stream with explicit limits.")]
        ///
        /// This is the convenient path for untrusted in-memory input.
        ///
        /// # Errors
        ///
        /// Returns an error if the decompressor cannot be built, or if the data is malformed,
        /// truncated, or exceeds `limits`. Bounds left unset on `limits` still receive this
        /// convenience's buffering caps.
        pub fn decompress_with_limits(
            input: impl $crate::InputData,
            resources: &$crate::Resources,
            limits: DecompressorLimits,
        ) -> Result<BytesView> {
            let input = $crate::InputData::into_view(input, resources);

            $crate::decompress(
                input,
                Decompressor::builder()
                    .limits(limits.for_buffered_output())
                    .build(resources)?,
            )
        }
    };
}

/// Generates `Compressor`, `Decompressor`, their builder aliases, `compress`, `decompress`, and
/// `decompress_with_limits` for one format.
macro_rules! define_format {
    (
        name = $name:literal,
        format = $format:ty,
        build_method = $build_method:ident,
        compressor_codec = $compressor_codec:ty,
        compressor_build = $compressor_build:tt,
        new_compressor = $new_compressor:expr,
        decompressor_codec = $decompressor_codec:ty,
        decompressor_build = $decompressor_build:tt,
        default_limits = $default_limits:expr,
        new_decompressor = $new_decompressor:expr,
        multi_stream_default = $multi_stream_default:expr,
    ) => {
        use bytesbuf::BytesView;
        use $crate::core::Output;
        use $crate::engine::Pump;
        use $crate::error::Result;
        use $crate::limits::DecompressorLimits;

        impl Default for $crate::CompressorBuilder<$format> {
            fn default() -> Self {
                $crate::CompressorBuilder::with_format(<$format>::new())
            }
        }

        impl Default for $crate::DecompressorBuilder<$format> {
            fn default() -> Self {
                $crate::DecompressorBuilder::with_format(<$format>::new())
            }
        }

        #[doc = concat!("Compresses a stream of byte sequences into ", $name, ".")]
        ///
        /// A push/pull state machine, driven through [`Compression`][crate::core::Compression]:
        /// supply input with `push`, take output with `pull`, and call `end_input` when there is no
        /// more input. Each pull returns at most one bounded chunk, so a stream of any length can be
        /// compressed with a bounded working set.
        ///
        /// The methods live on the trait rather than here, so code written against it works with
        /// every format, and with the runtime-format compressor that `build_format` returns.
        #[derive(Debug)]
        pub struct Compressor {
            pump: Pump,
            codec: $compressor_codec,
        }

        impl Compressor {
            /// Starts configuring a compressor.
            #[must_use]
            #[inline]
            pub fn builder() -> $crate::CompressorBuilder<$format> {
                $crate::CompressorBuilder::default()
            }
        }
        impl $crate::core::Compression for Compressor {
            type Mode = $crate::core::Compress;
        }

        impl $crate::core::CompressionInternal for Compressor {
            fn push(&mut self, input: BytesView) -> Result<()> {
                self.pump.push(input)
            }

            fn end_input(&mut self) {
                self.pump.end_input();
            }

            fn pull(&mut self, into: $crate::core::Destination) -> Result<Output> {
                self.pump.pull(&mut self.codec, into)
            }

            fn total_in(&self) -> u64 {
                self.pump.total_in()
            }

            fn total_out(&self) -> u64 {
                self.pump.total_out()
            }

            fn flush(&mut self) -> Result<()> {
                self.pump.flush()
            }
        }

        $crate::macros::define_compressor_build! {
            $compressor_build, $name, $format, $build_method, $new_compressor
        }

        #[doc = concat!("Decompresses a ", $name, " stream into a stream of byte sequences.")]
        ///
        /// Driven through [`Compression`][crate::core::Compression], like every other format's
        /// decompressor.
        ///
        /// # Security
        ///
        /// Compressed data can expand by orders of magnitude, so a decompressor pointed at untrusted
        /// input is a memory-exhaustion vector. This format's own default bounds apply unless
        /// [`DecompressorBuilder::limits`][crate::DecompressorBuilder::limits] overrides them.
        ///
        /// Output is provisional until the decompressor reports that it is done, because a checksum or
        /// trailer can reject the stream after the decompressor returns earlier chunks.
        #[derive(Debug)]
        pub struct Decompressor {
            pump: Pump,
            codec: $decompressor_codec,
        }

        impl Decompressor {
            /// Starts configuring a decompressor.
            #[must_use]
            #[inline]
            pub fn builder() -> $crate::DecompressorBuilder<$format> {
                $crate::DecompressorBuilder::default()
            }

            /// Replaces the cumulative counters so tests can reach limit boundaries cheaply.
            #[cfg(test)]
            pub(crate) const fn seed_counters(&mut self, total_in: u64, total_out: u64) {
                self.pump.seed_counters(total_in, total_out);
            }
        }
        impl $crate::core::Compression for Decompressor {
            type Mode = $crate::core::Decompress;
        }

        impl $crate::core::CompressionInternal for Decompressor {
            fn push(&mut self, input: BytesView) -> Result<()> {
                self.pump.push(input)
            }

            fn end_input(&mut self) {
                self.pump.end_input();
            }

            fn pull(&mut self, into: $crate::core::Destination) -> Result<Output> {
                self.pump.pull(&mut self.codec, into)
            }

            fn total_in(&self) -> u64 {
                self.pump.total_in()
            }

            fn total_out(&self) -> u64 {
                self.pump.total_out()
            }
        }

        $crate::macros::define_decompressor_build! {
            $decompressor_build,
            $name,
            $format,
            $build_method,
            $new_decompressor,
            $default_limits,
            $multi_stream_default
        }
    };
}

pub(crate) use define_compressor_build;
pub(crate) use define_decompressor_build;
pub(crate) use define_format;
