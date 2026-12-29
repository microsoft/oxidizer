// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::alloc::Allocator;

use bytesbuf::alloc::BufferAllocator;
use bytesbuf::{BytesBuf, BytesView};
use futures::{Stream, TryStreamExt};
use http_body::{Body, Frame};
use thread_aware::ThreadAware;
use tick::Clock;

use super::options::HttpBodyOptions;
use super::timeout_body::TimeoutBody;
use super::{HttpBody, StreamingBody};
#[cfg(any(feature = "json", test))]
use crate::json::JsonError;
use crate::{HttpError, Result};

/// A builder for HTTP bodies.
///
/// Uses [`BufferAllocator`] (defaulting to [`Global`](std::alloc::Global) with zero heap
/// overhead) for body allocations.
///
/// # Examples
///
/// ```
/// # fn main() {
/// # #[cfg(feature = "test-util")] {
/// # use http_extensions::{HttpBody, HttpBodyBuilder};
/// # let builder = HttpBodyBuilder::new_fake();
/// let text_body: HttpBody = builder.text("Hello world");
/// let empty_body: HttpBody = builder.empty();
/// let binary_body: HttpBody = builder.slice(&[1, 2, 3, 4]);
/// # }
/// # }
/// ```
#[derive(Debug, Clone, ThreadAware)]
pub struct HttpBodyBuilder {
    #[thread_aware(skip)]
    allocator: BufferAllocator,
    clock: Clock,
    pub(super) options: HttpBodyOptions,
}

impl HttpBodyBuilder {
    /// Creates a test-friendly [`HttpBodyBuilder`] instance with a frozen clock.
    #[cfg(any(feature = "test-util", test))]
    #[must_use]
    pub fn new_fake() -> Self {
        Self::new(&Clock::new_frozen())
    }

    /// Creates a new [`HttpBodyBuilder`] backed by [`Global`](std::alloc::Global).
    #[must_use]
    pub fn new(clock: &Clock) -> Self {
        Self {
            allocator: BufferAllocator::global(),
            clock: clock.clone(),
            options: HttpBodyOptions::default(),
        }
    }

    /// Creates a new [`HttpBodyBuilder`] backed by a custom [`Allocator`].
    #[must_use]
    pub fn new_in<A: Allocator + Send + Sync + 'static>(allocator: A, clock: &Clock) -> Self {
        Self {
            allocator: BufferAllocator::new(allocator),
            clock: clock.clone(),
            options: HttpBodyOptions::default(),
        }
    }

    /// Returns the allocator backing body allocations created by this builder.
    #[must_use]
    pub fn allocator(&self) -> &BufferAllocator {
        &self.allocator
    }

    /// Overrides selected default [`HttpBodyOptions`] for bodies created by this builder.
    #[must_use]
    pub fn with_options(mut self, options: HttpBodyOptions) -> Self {
        self.options = options.merge(&self.options);
        self
    }

    /// Creates an `HttpBody` from any body implementation.
    pub fn body<B>(&self, body: B) -> HttpBody
    where
        B: Body<Data = BytesView, Error: Into<HttpError>> + Send + 'static,
    {
        let body = match self.options.timeout {
            Some(timeout) => StreamingBody::new(TimeoutBody::new(body, timeout, &self.clock)),
            None => StreamingBody::new(body),
        };
        HttpBody::from_streaming(body, self.options)
    }

    /// Creates a body from a stream of byte chunks.
    ///
    /// # Examples
    ///
    /// ```
    /// # fn main() {
    /// # #[cfg(feature = "test-util")] {
    /// # use http_extensions::{HttpBodyBuilder, HttpError};
    /// # use bytesbuf::{BytesBuf, BytesView};
    /// # let builder = HttpBodyBuilder::new_fake();
    /// let chunks = vec![
    ///     Ok(BytesBuf::from_slice(b"hello ").into_view()),
    ///     Ok(BytesBuf::from_slice(b"world").into_view()),
    /// ];
    /// let body = builder.stream(futures::stream::iter(chunks));
    /// assert_eq!(body.content_length(), None);
    /// # }
    /// # }
    /// ```
    pub fn stream<S>(&self, stream: S) -> HttpBody
    where
        S: Stream<Item = Result<BytesView>> + Send + 'static,
    {
        use http_body_util::StreamBody;

        let framed = stream.map_ok(Frame::data);
        self.body(StreamBody::new(framed))
    }

    /// Creates a body from text.
    pub fn text(&self, str: impl AsRef<str>) -> HttpBody {
        self.slice(str.as_ref().as_bytes())
    }

    /// Creates a body from a slice of bytes.
    pub fn slice(&self, data: impl AsRef<[u8]>) -> HttpBody {
        self.bytes(BytesBuf::from_slice_in(data.as_ref(), self.allocator.clone()).into_view())
    }

    /// Creates a body from an existing `BytesView`.
    pub fn bytes(&self, b: impl Into<BytesView>) -> HttpBody {
        HttpBody::from_bytes(b.into(), self.options)
    }

    /// Creates an empty body (zero bytes).
    pub fn empty(&self) -> HttpBody {
        HttpBody::from_empty(self.options)
    }

    #[cfg(any(feature = "json", test))]
    /// Creates a body from a JSON-serializable value.
    ///
    /// # Errors
    ///
    /// Returns an error if the JSON serialization fails.
    pub fn json<T: serde_core::ser::Serialize>(&self, data: &T) -> std::result::Result<HttpBody, JsonError> {
        let mut buf = BytesBuf::new_in(self.allocator.clone());
        serde_json::to_writer(&mut buf, data).map_err(JsonError::serialization)?;
        Ok(self.bytes(buf.into_view()))
    }
}

impl AsRef<Clock> for HttpBodyBuilder {
    fn as_ref(&self) -> &Clock {
        &self.clock
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::alloc::{AllocError, Global, Layout};
    use std::pin::pin;
    use std::ptr::NonNull;
    use std::sync::{Arc, Mutex};
    use std::task::{Context, Poll};
    use std::time::Duration;

    use bytes::Bytes;
    use futures::executor::block_on;
    use futures::stream;
    use ohno::Labeled as _;
    use serde::Serialize;
    use static_assertions::assert_impl_all;
    use tick::ClockControl;

    use super::*;
    use crate::testing::{create_stream_body, create_stream_body_from_chunks};

    #[derive(Clone, Debug)]
    struct RecordingAlloc(Arc<Mutex<Vec<usize>>>);

    // SAFETY: Delegates directly to `Global`.
    unsafe impl Allocator for RecordingAlloc {
        fn allocate(&self, layout: Layout) -> std::result::Result<NonNull<[u8]>, AllocError> {
            self.0.lock().unwrap().push(layout.size());
            Global.allocate(layout)
        }

        unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
            // SAFETY: Forwarding to `Global`.
            unsafe { Global.deallocate(ptr, layout) };
        }
    }

    #[test]
    fn transforming_keeps_the_policies_the_body_already_had() {
        let builder = HttpBodyBuilder::new_fake();
        let strict = HttpBodyOptions::default().buffer_limit(7).timeout(Duration::from_secs(3));
        let body = builder.with_options(strict).stream(futures::stream::empty());
        let transformed = body.map(Ok).unwrap();
        assert_eq!(transformed.options, strict);
    }

    #[test]
    fn transforming_preserves_the_source_idle_timeout() {
        let control = ClockControl::new();
        let builder = HttpBodyBuilder::new(&control.to_clock()).with_options(HttpBodyOptions::default().timeout(Duration::from_secs(1)));
        let options = HttpBodyOptions::default().timeout(Duration::from_millis(100));
        let source = builder.with_options(options).stream(stream::pending());
        let mut body = pin!(source.map(Ok).unwrap());
        let waker = futures::task::noop_waker();
        let mut cx = Context::from_waker(&waker);

        assert!(body.as_mut().poll_frame(&mut cx).is_pending());
        control.advance(Duration::from_millis(101));

        let Poll::Ready(Some(Err(error))) = body.as_mut().poll_frame(&mut cx) else {
            panic!("the source idle timeout must still fire after transformation");
        };
        assert_eq!(error.label(), "body_timeout");
    }

    #[test]
    fn body_options_update_a_buffered_body() {
        let lenient = HttpBodyOptions::default().buffer_limit(99);
        let transformed = HttpBodyBuilder::new_fake().with_options(lenient).text("hello");
        assert_eq!(transformed.options, lenient);
    }

    #[test]
    fn body_options_override_builder_defaults() {
        let defaults = HttpBodyOptions::default().buffer_limit(99).timeout(Duration::from_secs(30));
        let overrides = HttpBodyOptions::default().buffer_limit(7).timeout(Duration::from_secs(3));
        let wrapped = HttpBodyBuilder::new_fake()
            .with_options(defaults)
            .with_options(overrides)
            .stream(stream::pending());
        assert_eq!(wrapped.options, overrides);
    }

    #[test]
    fn assert_send_and_sync() {
        assert_impl_all!(HttpBodyBuilder: Send, Sync, AsRef<Clock>, std::fmt::Debug);
    }

    #[test]
    fn new_with_global_allocator() {
        let clock = Clock::new_frozen();
        let builder = HttpBodyBuilder::new(&clock);
        let body = builder.text("test");
        assert_eq!(body.content_length(), Some(4));
        let _clock: &Clock = builder.as_ref();
    }

    #[test]
    fn new_accepts_a_custom_allocator() {
        let clock = Clock::new_frozen();
        let sizes = Arc::new(Mutex::new(Vec::new()));
        let builder = HttpBodyBuilder::new_in(RecordingAlloc(Arc::clone(&sizes)), &clock);
        let body = builder.text("hello");
        let data = BytesView::try_from(body).unwrap();
        assert_eq!(data.len(), 5);
        assert!(!sizes.lock().unwrap().is_empty());
    }

    #[test]
    fn text_slice_bytes_and_empty_creation() {
        let builder = HttpBodyBuilder::new_fake();
        assert_eq!(block_on(builder.text("hello world").into_text()).unwrap(), "hello world");
        assert_eq!(block_on(builder.text(String::from("hello")).into_text()).unwrap(), "hello");
        assert_eq!(block_on(builder.slice([1, 2, 3, 4]).into_bytes()).unwrap(), &[1, 2, 3, 4]);
        assert_eq!(builder.bytes(BytesBuf::from_slice(b"test").into_view()).content_length(), Some(4));
        assert_eq!(builder.bytes(Bytes::from_static(b"test")).content_length(), Some(4));
        assert_eq!(builder.empty().content_length(), Some(0));
    }

    #[test]
    fn stream_body_creation() {
        let builder = HttpBodyBuilder::new_fake();
        let body = create_stream_body_from_chunks(&builder, &[b"hello ", b"world"], &HttpBodyOptions::default());
        assert_eq!(body.content_length(), None);
        assert_eq!(block_on(body.into_text()).unwrap(), "hello world");
        let empty = create_stream_body(&builder, b"", &HttpBodyOptions::default());
        assert!(block_on(empty.into_bytes()).unwrap().is_empty());
    }

    #[test]
    fn stream_with_timeout_returns_data_before_timeout() {
        let clock = ClockControl::new().to_clock();
        let builder = HttpBodyBuilder::new(&clock);
        let chunks: Vec<Result<BytesView>> = [b"hello " as &[u8], b"world"]
            .iter()
            .map(|c| Ok(BytesBuf::from_slice(c).into_view()))
            .collect();
        let options = HttpBodyOptions::default().timeout(Duration::from_secs(30));
        let body = builder.with_options(options).stream(stream::iter(chunks));
        assert_eq!(block_on(body.into_text()).unwrap(), "hello world");
    }

    #[test]
    fn body_with_max_duration_timeout_still_returns_data() {
        let builder = HttpBodyBuilder::new_fake();
        let options = HttpBodyOptions::default().timeout(Duration::MAX);
        let body = builder
            .with_options(options)
            .body(http_body_util::Full::new(BytesBuf::from_slice(b"hello").into_view()));
        assert_eq!(block_on(body.into_bytes()).unwrap(), b"hello");
    }

    #[test]
    fn json_uses_the_supplied_allocator() {
        let sizes = Arc::new(Mutex::new(Vec::new()));
        let builder = HttpBodyBuilder::new_in(RecordingAlloc(Arc::clone(&sizes)), &Clock::new_frozen());
        let body = builder.json(&["caller", "memory"]).unwrap();
        assert_eq!(BytesView::try_from(body).unwrap(), br#"["caller","memory"]"#);
        assert!(!sizes.lock().unwrap().is_empty());
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "the large-payload output-slice-count check is native-only; Miri retains small JSON serialization and supplied-memory-provider coverage"
    )]
    fn json_serialization_makes_few_memory_allocations() {
        #[derive(Serialize)]
        struct LargePayload {
            items: Vec<Item>,
        }

        #[derive(Serialize)]
        struct Item {
            id: u32,
            name: String,
            description: String,
            value: f64,
        }

        let payload = LargePayload {
            items: (0..300)
                .map(|i| Item {
                    id: i,
                    name: format!("item-name-{i:04}"),
                    description: format!("This is a longer description for item number {i:04}"),
                    value: f64::from(i) * 1.5,
                })
                .collect(),
        };

        let expected_size = serde_json::to_vec(&payload).unwrap().len();
        let builder = HttpBodyBuilder::new(&Clock::new_frozen());
        let body = builder.json(&payload).unwrap();
        let bytes_view = body.into_bytes_no_buffering().unwrap();
        assert_eq!(bytes_view.len(), expected_size);
        let block_count = bytes_view.slices().count();
        assert!(block_count <= 6, "expected at most 6 blocks for ~30 KB JSON, got {block_count}");
    }

    #[test]
    fn builder_merges_per_call_options_with_defaults() {
        let clock = Clock::new_frozen();
        let builder_options = HttpBodyOptions::default().timeout(Duration::from_secs(30));
        let builder = HttpBodyBuilder::new(&clock).with_options(builder_options);
        let per_call = HttpBodyOptions::default().timeout(Duration::from_secs(5));
        let body = builder.with_options(per_call).stream(stream::iter(Vec::<Result<BytesView>>::new()));
        assert_eq!(body.content_length(), None);
    }

    #[test]
    fn fake_builder_works_with_timeouts() {
        let options = HttpBodyOptions::default().timeout(Duration::from_secs(1));
        let builder = HttpBodyBuilder::new_fake();

        let result = block_on(create_stream_body(&builder, b"Hello World", &options).into_text()).unwrap();

        assert_eq!(result, "Hello World");
    }
}
