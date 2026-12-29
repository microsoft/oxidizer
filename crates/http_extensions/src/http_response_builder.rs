// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::borrow::Cow;

use bytesbuf::BytesView;
use futures::Stream;
use http::header::CONTENT_TYPE;
use http::{HeaderName, HeaderValue, Version};

use crate::http_utils::{CONTENT_TYPE_TEXT, try_content_length_header, try_header};
use crate::{HttpBody, HttpBodyBuilder, HttpError, HttpResponse, Result};

/// A builder for HTTP responses.
///
/// Methods on `HttpResponseBuilder` can be chained.
/// They set headers, status codes, and body types.
///
/// > Note:
/// > Application code can use this builder.
/// > Its main purpose is to test HTTP handlers and middleware.
/// > [`HttpResponseBuilder::new_fake`] creates responses without an HTTP context.
///
/// # Examples
///
/// ```
/// # fn main() {
/// # #[cfg(feature = "test-util")] {
/// # (|| {
/// # use http_extensions::{HttpBodyBuilder, HttpError, HttpResponse, HttpResponseBuilder};
/// # let builder = HttpBodyBuilder::new_fake();
/// // Create a response builder.
/// let response_builder = HttpResponseBuilder::new(&builder);
///
/// // Set the response values.
/// let response_builder = response_builder
///     .text("Hello world")
///     .status(200)
///     .header("X-Custom-Header", "value");
///
/// // Build the response.
/// let response: HttpResponse = response_builder.build()?;
///
/// # Ok::<(), HttpError>(())
/// # })().unwrap();
/// # }
/// # }
/// ```
#[derive(Debug)]
#[must_use]
pub struct HttpResponseBuilder<'a> {
    body_builder: Cow<'a, HttpBodyBuilder>,
    builder: http::response::Builder,
    body: Option<Result<HttpBody>>,
    content_type: Option<HeaderValue>,
}

impl HttpResponseBuilder<'static> {
    /// Creates a new response builder instance for testing.
    ///
    /// This method creates a builder without an existing body builder.
    /// Use it to set headers, a status code, and a body in tests.
    ///
    /// The `test-util` feature must be enabled to use this method.
    ///
    /// # Examples
    ///
    /// ```
    /// # fn main() {
    /// # #[cfg(feature = "test-util")] {
    /// # (|| {
    /// # use http_extensions::{HttpBodyBuilder, HttpError, HttpResponseBuilder};
    /// let response = HttpResponseBuilder::new_fake()
    ///     .status(200)
    ///     .text("Test response")
    ///     .build()?;
    /// # Ok::<(), HttpError>(())
    /// # })().unwrap();
    /// # }
    /// # }
    /// ```
    #[cfg(any(feature = "test-util", test))]
    pub fn new_fake() -> Self {
        Self {
            body_builder: Cow::Owned(HttpBodyBuilder::new_fake()),
            builder: http::response::Builder::new(),
            body: None,
            content_type: None,
        }
    }
}

impl<'a> HttpResponseBuilder<'a> {
    /// Creates a new response builder instance with the given body builder.
    pub fn new(builder: &'a HttpBodyBuilder) -> Self {
        Self {
            body_builder: Cow::Borrowed(builder),
            builder: http::response::Builder::new(),
            body: None,
            content_type: None,
        }
    }
}

impl HttpResponseBuilder<'_> {
    /// Sets a plain text body for the response.
    ///
    /// Automatically sets the `Content-Type` header to `text/plain`.
    /// If the `Content-Type` header is already set, it will not override it.
    ///
    /// This method always encodes the provided string as UTF-8.
    ///
    /// # Examples
    ///
    /// ```
    /// # fn main() {
    /// # #[cfg(feature = "test-util")] {
    /// # (|| {
    /// # use http_extensions::{HttpBodyBuilder, HttpError, HttpResponseBuilder};
    /// # let builder = HttpBodyBuilder::new_fake();
    /// let response_builder = HttpResponseBuilder::new(&builder)
    ///     .status(200)
    ///     .text("Hello world");
    ///
    /// # Ok::<(), HttpError>(())
    /// # })().unwrap();
    /// # }
    /// # }
    /// ```
    pub fn text(mut self, data: impl AsRef<str>) -> Self {
        let body = self.body_builder.text(data);
        self.content_type = Some(CONTENT_TYPE_TEXT);
        self.body(body)
    }

    /// Sets a byte sequence as the response body.
    ///
    /// Use this when you need to send raw binary data.
    /// Unlike [`text`](Self::text), this method does not set a `Content-Type` header.
    ///
    /// # Examples
    ///
    /// ```
    /// # fn main() {
    /// # #[cfg(feature = "test-util")] {
    /// # (|| {
    /// # use http_extensions::{HttpBodyBuilder, HttpError, HttpResponseBuilder};
    /// # use bytesbuf::BytesView;
    /// # let builder = HttpBodyBuilder::new_fake();
    /// // Create a BytesView over some bytes
    /// let payload = BytesView::copied_from_slice(b"hello world", &builder);
    ///
    /// let response_builder = HttpResponseBuilder::new(&builder)
    ///     .status(200)
    ///     .bytes(payload);
    ///
    /// # Ok::<(), HttpError>(())
    /// # })().unwrap();
    /// # }
    /// # }
    /// ```
    pub fn bytes(self, b: impl Into<BytesView>) -> Self {
        let body = self.body_builder.bytes(b);
        self.body(body)
    }

    /// Sets a JSON-serialized body for the response.
    ///
    /// Converts any `serde::Serialize` value to JSON:
    ///
    /// - It sets `Content-Type` to `application/json` if the header is absent.
    /// - It encodes the data as UTF-8.
    ///
    /// This method requires the `json` feature to be enabled.
    ///
    /// # Examples
    ///
    /// ```
    /// # fn main() {
    /// # #[cfg(feature = "test-util")] {
    /// # (|| {
    /// # use serde_json::json;
    /// # use http_extensions::{HttpBodyBuilder, HttpError, HttpResponseBuilder};
    /// # let builder = HttpBodyBuilder::new_fake();
    /// let json_value = json!({ "id": 42, "name": "Alice" });
    /// let response_builder = HttpResponseBuilder::new(&builder)
    ///     .status(200)
    ///     .json(&json_value);
    ///
    /// # Ok::<(), HttpError>(())
    /// # })().unwrap();
    /// # }
    /// # }
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an error if JSON serialization fails.
    #[cfg(any(feature = "json", test))]
    pub fn json<T: serde_core::ser::Serialize>(mut self, data: &T) -> Self {
        let body = self.body_builder.json(data).map_err(HttpError::from);
        self.content_type = Some(crate::http_utils::CONTENT_TYPE_JSON);
        self.body_result(body)
    }

    /// Sets the HTTP status code for the response.
    ///
    /// # Examples
    ///
    /// ```
    /// # fn main() {
    /// # #[cfg(feature = "test-util")] {
    /// # (|| {
    /// # use http_extensions::{HttpBodyBuilder, HttpError, HttpResponseBuilder};
    /// # use http::StatusCode;
    /// # let builder = HttpBodyBuilder::new_fake();
    /// let response_builder = HttpResponseBuilder::new(&builder)
    ///     .status(StatusCode::OK)
    ///     .status(200); // You can also use integers
    ///
    /// # Ok::<(), HttpError>(())
    /// # })().unwrap();
    /// # }
    /// # }
    /// ```
    pub fn status(mut self, status: impl TryInto<http::StatusCode, Error: Into<http::Error>>) -> Self {
        self.builder = self.builder.status(status);
        self
    }

    /// Sets the HTTP protocol version for the response.
    ///
    /// # Examples
    ///
    /// ```
    /// # fn main() {
    /// # #[cfg(feature = "test-util")] {
    /// # (|| {
    /// # use http_extensions::{HttpBodyBuilder, HttpError, HttpResponseBuilder};
    /// # use http::Version;
    /// # let builder = HttpBodyBuilder::new_fake();
    /// let response_builder = HttpResponseBuilder::new(&builder).version(Version::HTTP_2);
    ///
    /// # Ok::<(), HttpError>(())
    /// # })().unwrap();
    /// # }
    /// # }
    /// ```
    pub fn version(mut self, version: Version) -> Self {
        self.builder = self.builder.version(version);
        self
    }

    /// Adds an extension to the response.
    ///
    /// Extensions are typed data attached to a response.
    /// Middleware and handlers can read them.
    ///
    /// # Examples
    ///
    /// ```
    /// # fn main() {
    /// # #[cfg(feature = "test-util")] {
    /// # use http_extensions::HttpResponseBuilder;
    /// #[derive(Clone)]
    /// struct RequestId(String);
    ///
    /// let response = HttpResponseBuilder::new_fake()
    ///     .status(200)
    ///     .extension(RequestId("req-123".to_string()))
    ///     .build()
    ///     .unwrap();
    /// # }
    /// # }
    /// ```
    pub fn extension<T>(mut self, extension: T) -> Self
    where
        T: Clone + Send + Sync + 'static,
    {
        self.builder = self.builder.extension(extension);
        self
    }

    /// Adds a header to the response.
    ///
    /// This method accepts any type that can be converted to a [`HeaderName`] and [`HeaderValue`].
    /// It returns `self` to enable method chaining.
    ///
    /// # Performance
    ///
    /// Reuse `HeaderName` and `HeaderValue` instances for fixed values.
    /// This avoids repeated parsing.
    ///
    /// # Examples
    ///
    /// ```
    /// # fn main() {
    /// # #[cfg(feature = "test-util")] {
    /// # (|| {
    /// # use http::header::CACHE_CONTROL;
    /// # use http::HeaderValue;
    /// # use http_extensions::{HttpBodyBuilder, HttpError, HttpResponseBuilder};
    /// # let builder = HttpBodyBuilder::new_fake();
    /// // Create the HeaderValue once.
    /// let header_value = HeaderValue::from_static("no-cache");
    ///
    /// let response_builder = HttpResponseBuilder::new(&builder)
    ///     .header(CACHE_CONTROL, header_value.clone()) // Reuse the HeaderValue.
    ///     .header("X-Custom-Header", "value");
    ///
    /// # Ok::<(), HttpError>(())
    /// # })().unwrap();
    /// # }
    /// # }
    /// ```
    pub fn header(
        mut self,
        key: impl TryInto<HeaderName, Error: Into<http::Error>>,
        value: impl TryInto<HeaderValue, Error: Into<http::Error>>,
    ) -> Self {
        self.builder = self.builder.header(key, value);
        self
    }

    /// Provides mutable access to the response headers.
    ///
    /// Use this when you need to manipulate headers directly.
    /// For simple header addition, prefer using the [`header`](Self::header) method.
    ///
    /// When the builder has errors, this method will return `None`.
    ///
    /// # Examples
    ///
    /// ```
    /// # fn main() {
    /// # #[cfg(feature = "test-util")] {
    /// # (|| {
    /// # use http_extensions::{HttpBodyBuilder, HttpError, HttpResponseBuilder};
    /// # let builder = HttpBodyBuilder::new_fake();
    /// let mut response_builder = HttpResponseBuilder::new(&builder);
    ///
    /// if let Some(headers) = response_builder.headers_mut() {
    ///     headers.insert("X-Custom-Header", "value".parse().unwrap());
    /// }
    ///
    /// # Ok::<(), HttpError>(())
    /// # })().unwrap();
    /// # }
    /// # }
    /// ```
    ///
    /// With `http_headers` (`http`, `headers-location`, `headers-etag`, `headers-set-cookie`),
    /// encode typed response fields into `headers_mut()` and decode them from the built response:
    ///
    /// ```rust
    /// # use std::error::Error;
    /// # #[tokio::main]
    /// # async fn main() -> Result<(), Box<dyn Error>> {
    /// use bytesbuf::mem::GlobalPool;
    /// use http::header::ETAG;
    /// use http_extensions::{HttpBodyBuilder, HttpResponseBuilder};
    /// use http_headers::headers::{
    ///     ETag, ETagOwned, Location, LocationOwned, SetCookie, SetCookieOwned,
    /// };
    /// use http_headers::sink::FieldSinkExt;
    /// use tick::Clock;
    ///
    /// let clock = Clock::new_tokio();
    /// let body_builder = HttpBodyBuilder::new(GlobalPool::new(), &clock);
    ///
    /// let mut builder = HttpResponseBuilder::new(&body_builder).status(201);
    /// if let Some(headers) = builder.headers_mut() {
    ///     let mut session = SetCookieOwned::new();
    ///     session.push_str("session=abc; Path=/; HttpOnly; Secure")?;
    ///     let mut prefs = SetCookieOwned::new();
    ///     prefs.push_str("theme=dark; Path=/")?;
    ///
    ///     headers
    ///         .set_location(LocationOwned::try_from("/v1/items/7")?)?
    ///         .set_etag(ETagOwned::strong("v1")?)?
    ///         .append_set_cookie(session)?
    ///         .append_set_cookie(prefs)?;
    /// }
    /// let response = builder.build()?;
    ///
    /// assert_eq!(
    ///     Location::view(&response)?.expect("location").to_str()?,
    ///     "/v1/items/7"
    /// );
    /// assert_eq!(ETag::view(&response)?.expect("etag").opaque_tag(), b"v1");
    /// assert_eq!(
    ///     SetCookie::view(&response)?
    ///         .expect("set-cookie")
    ///         .iter()
    ///         .count(),
    ///     2
    /// );
    ///
    /// // Malformed input surfaces as `http_headers::DecodeError`.
    /// let bad_etag = HttpResponseBuilder::new(&body_builder)
    ///     .header(ETAG, "missing-quotes")
    ///     .build()?;
    /// assert!(ETag::view(&bad_etag).is_err());
    /// # Ok(())
    /// # }
    /// ```
    pub fn headers_mut(&mut self) -> Option<&mut http::HeaderMap<HeaderValue>> {
        self.builder.headers_mut()
    }

    /// Sets the response body directly.
    ///
    /// Use this when you already have an `HttpBody` instance.
    /// For most cases, prefer the more specific methods like
    /// [`text`](Self::text) or [`bytes`](Self::bytes).
    ///
    /// # Examples
    ///
    /// ```
    /// # fn main() {
    /// # #[cfg(feature = "test-util")] {
    /// # (|| {
    /// # use http_extensions::{HttpBodyBuilder, HttpError, HttpResponseBuilder};
    /// # use http_extensions::HttpBody;
    /// # let builder = HttpBodyBuilder::new_fake();
    /// # let custom_body = builder.text("custom");
    /// let response_builder = HttpResponseBuilder::new(&builder).body(custom_body);
    ///
    /// # Ok::<(), HttpError>(())
    /// # })().unwrap();
    /// # }
    /// # }
    /// ```
    pub fn body(self, body: HttpBody) -> Self {
        self.body_result(Ok(body))
    }

    /// Sets the response body from a result that can contain an error.
    ///
    /// Methods that can fail during body creation use this method internally.
    fn body_result(mut self, body: Result<HttpBody>) -> Self {
        self.body = Some(body);
        self
    }

    /// Creates a response from the current configuration.
    ///
    /// This method consumes the `HttpResponseBuilder` instance. It automatically sets
    /// appropriate headers based on the body, such as `Content-Length` and `Content-Type`,
    /// if they have not been set already.
    ///
    /// # Examples
    ///
    /// ```
    /// # fn main() {
    /// # #[cfg(feature = "test-util")] {
    /// # (|| {
    /// # use http_extensions::{HttpBodyBuilder, HttpError, HttpResponse, HttpResponseBuilder};
    /// # let builder = HttpBodyBuilder::new_fake();
    /// let response: HttpResponse = HttpResponseBuilder::new(&builder)
    ///     .status(200)
    ///     .text("Success")
    ///     .build()?;
    /// # Ok::<(), HttpError>(())
    /// # })().unwrap();
    /// # }
    /// # }
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - An error prevented response construction
    /// - Body processing failed
    pub fn build(mut self) -> Result<HttpResponse> {
        let body = self.body.take().unwrap_or_else(|| Ok(self.body_builder.empty()))?;

        if let Some(length) = body.content_length() {
            try_content_length_header(&mut self.builder, length);
        }

        if let Some(content_type) = self.content_type.take() {
            try_header(&mut self.builder, CONTENT_TYPE, content_type);
        }

        let body = self.builder.body(body)?;

        Ok(body)
    }

    /// Sets a custom body implementation as the response body.
    ///
    /// This is useful when you have a custom body implementation that implements
    /// the `http_body::Body` trait and want to use it with the `HttpResponseBuilder`.
    ///
    /// # Examples
    ///
    /// ```
    /// # fn main() {
    /// # #[cfg(feature = "test-util")] {
    /// # use std::pin::Pin;
    /// # use std::task::{Context, Poll};
    /// # use http_body::Body;
    /// # use http_extensions::{HttpBodyBuilder, HttpError, HttpResponseBuilder};
    /// # use bytesbuf::BytesView;
    /// // Your custom body type
    /// #[derive(Default)]
    /// struct CustomBody;
    ///
    /// // Implement the `Body` trait for your custom body type.
    /// impl Body for CustomBody {
    ///     type Data = BytesView;
    ///     type Error = HttpError;
    ///
    ///     fn poll_frame(
    ///         self: Pin<&mut Self>,
    ///         _cx: &mut Context<'_>,
    ///     ) -> Poll<Option<Result<http_body::Frame<Self::Data>, Self::Error>>> {
    ///         // Implementation details...
    ///         Poll::Ready(None)
    ///     }
    /// }
    ///
    /// # let builder = HttpBodyBuilder::new_fake();
    /// let response_builder = HttpResponseBuilder::new(&builder)
    ///     .status(200)
    ///     .custom_body(CustomBody::default());
    /// # }
    /// # }
    /// ```
    pub fn custom_body<B>(self, body: B) -> Self
    where
        B: http_body::Body<Data = BytesView, Error: Into<HttpError>> + Send + 'static,
    {
        let body = self.body_builder.body(body);
        self.body(body)
    }

    /// Sets a streaming body for the response.
    ///
    /// This is a convenience wrapper around [`custom_body`](Self::custom_body) that accepts
    /// a [`Stream`] of [`BytesView`] chunks. It avoids the need to manually wrap
    /// the stream in a [`StreamBody`][http_body_util::StreamBody].
    ///
    /// Note that streaming bodies do not have a known content length, so the
    /// `Content-Length` header will not be set automatically.
    ///
    /// # Examples
    ///
    /// ```
    /// # fn main() {
    /// # #[cfg(feature = "test-util")] {
    /// # (|| {
    /// # use http_extensions::{HttpBodyBuilder, HttpError, HttpResponseBuilder};
    /// # use bytesbuf::BytesView;
    /// # let body_builder = HttpBodyBuilder::new_fake();
    /// let chunks = vec![
    ///     Ok(BytesView::copied_from_slice(b"hello ", &body_builder)),
    ///     Ok(BytesView::copied_from_slice(b"world", &body_builder)),
    /// ];
    /// let response = HttpResponseBuilder::new(&body_builder)
    ///     .status(200)
    ///     .stream(futures::stream::iter(chunks))
    ///     .build()?;
    /// # Ok::<(), HttpError>(())
    /// # })().unwrap();
    /// # }
    /// # }
    /// ```
    pub fn stream<S>(self, stream: S) -> Self
    where
        S: Stream<Item = Result<BytesView>> + Send + 'static,
    {
        let body = self.body_builder.stream(stream);
        self.body(body)
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use futures::executor::block_on;
    use http::StatusCode;
    use http::header::CONTENT_LENGTH;
    use serde::Serialize;

    use super::*;
    use crate::testing::{SingleChunkBody, create_stream_body_from_chunks};
    use crate::{HeaderMapExt, HttpBodyOptions};

    #[test]
    fn new_with_borrowed_builder() {
        let builder = HttpBodyBuilder::new_fake();
        let response_builder = HttpResponseBuilder::new(&builder);
        let response = response_builder.text("test").build().unwrap();
        assert_eq!(block_on(response.into_body().into_text()).unwrap(), "test");
    }

    #[test]
    fn json_body_ok() {
        let response = HttpResponseBuilder::new_fake().json(&JsonData { id: 42 }).build().unwrap();
        assert_eq!(response.headers().get_value_or(CONTENT_LENGTH, 0), 9);
        assert_eq!(response.headers().get_str_value_or(CONTENT_TYPE, ""), "application/json");
        assert_eq!(block_on(response.into_body().into_text()).unwrap(), "{\"id\":42}");
    }

    #[test]
    fn json_does_not_override_existing_content_type() {
        let response = HttpResponseBuilder::new_fake()
            .header(CONTENT_TYPE, "application/custom")
            .json(&JsonData { id: 42 })
            .build()
            .unwrap();

        assert_eq!(response.headers().get_str_value_or(CONTENT_TYPE, ""), "application/custom");
    }

    #[test]
    fn text_body_ok() {
        let response = HttpResponseBuilder::new_fake().text("hello").build().unwrap();
        assert_eq!(response.headers().get_value_or(CONTENT_LENGTH, 0), 5);
        assert_eq!(response.headers().get_str_value_or(CONTENT_TYPE, ""), "text/plain");
        assert_eq!(block_on(response.into_body().into_text()).unwrap(), "hello");
    }

    #[test]
    fn text_does_not_override_existing_content_type() {
        let response = HttpResponseBuilder::new_fake()
            .header(CONTENT_TYPE, "text/custom")
            .text("hello")
            .build()
            .unwrap();

        assert_eq!(response.headers().get_str_value_or(CONTENT_TYPE, ""), "text/custom");
    }

    #[test]
    fn status_with_status_code() {
        let response = HttpResponseBuilder::new_fake()
            .status(StatusCode::NOT_FOUND)
            .text("not found")
            .build()
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    #[test]
    fn version_setting() {
        let response = HttpResponseBuilder::new_fake()
            .version(Version::HTTP_2)
            .text("hello")
            .build()
            .unwrap();
        assert_eq!(response.version(), Version::HTTP_2);
    }

    #[test]
    fn header_with_string_key_value() {
        let response = HttpResponseBuilder::new_fake()
            .header("X-Custom-Header", "custom-value")
            .text("hello")
            .build()
            .unwrap();

        assert_eq!(response.headers().get("X-Custom-Header").unwrap(), "custom-value");
    }

    #[test]
    fn header_with_header_name_value() {
        let header_name = HeaderName::from_static("x-test-header");
        let header_value = HeaderValue::from_static("test-value");

        let response = HttpResponseBuilder::new_fake()
            .header(header_name.clone(), header_value.clone())
            .text("hello")
            .build()
            .unwrap();

        assert_eq!(response.headers().get(&header_name).unwrap(), &header_value);
    }

    #[test]
    fn headers_mut_access() {
        let mut response_builder = HttpResponseBuilder::new_fake();

        // Test successful access to headers_mut
        if let Some(headers) = response_builder.headers_mut() {
            headers.insert("X-Mut-Header", "mut-value".parse().unwrap());
        }

        let response = response_builder.text("hello").build().unwrap();
        assert_eq!(response.headers().get("X-Mut-Header").unwrap(), "mut-value");
    }

    #[test]
    fn multiple_headers() {
        let response = HttpResponseBuilder::new_fake()
            .header("X-Header-1", "value1")
            .header("X-Header-2", "value2")
            .header("X-Header-3", "value3")
            .text("hello")
            .build()
            .unwrap();

        assert_eq!(response.headers().get("X-Header-1").unwrap(), "value1");
        assert_eq!(response.headers().get("X-Header-2").unwrap(), "value2");
        assert_eq!(response.headers().get("X-Header-3").unwrap(), "value3");
    }

    #[test]
    fn direct_body_setting() {
        let body = HttpBodyBuilder::new_fake().text("direct body");
        let response = HttpResponseBuilder::new_fake().body(body).build().unwrap();

        assert_eq!(block_on(response.into_body().into_text()).unwrap(), "direct body");
    }

    #[test]
    fn chained_operations() {
        let response = HttpResponseBuilder::new_fake()
            .status(201)
            .version(Version::HTTP_11)
            .header("X-Custom", "value")
            .header(CONTENT_TYPE, "application/custom")
            .text("chained")
            .build()
            .unwrap();

        assert_eq!(response.status(), StatusCode::CREATED);
        assert_eq!(response.version(), Version::HTTP_11);
        assert_eq!(response.headers().get("X-Custom").unwrap(), "value");
        assert_eq!(response.headers().get(CONTENT_TYPE).unwrap(), "application/custom");
        assert_eq!(block_on(response.into_body().into_text()).unwrap(), "chained");
    }

    #[test]
    fn custom_body_functionality() {
        let builder = HttpBodyBuilder::new_fake();
        let body = create_stream_body_from_chunks(&builder, &[b"custom", b" body", b" content"], &HttpBodyOptions::default());

        let response = HttpResponseBuilder::new_fake().body(body).build().unwrap();

        assert_eq!(block_on(response.into_body().into_text()).unwrap(), "custom body content");
    }

    #[test]
    fn custom_body_sets_body_from_custom_body_impl() {
        let builder = HttpBodyBuilder::new_fake();

        let response = HttpResponseBuilder::new_fake()
            .status(200)
            .custom_body(SingleChunkBody::new(BytesView::copied_from_slice(b"custom payload", &builder)))
            .build()
            .unwrap();

        assert_eq!(block_on(response.into_body().into_text()).unwrap(), "custom payload");
    }

    #[test]
    fn stream_sets_body_from_chunks() {
        let builder = HttpBodyBuilder::new_fake();
        let chunks: Vec<crate::Result<BytesView>> = vec![
            Ok(BytesView::copied_from_slice(b"hello ", &builder)),
            Ok(BytesView::copied_from_slice(b"streaming ", &builder)),
            Ok(BytesView::copied_from_slice(b"world", &builder)),
        ];

        let response = HttpResponseBuilder::new_fake()
            .status(200)
            .stream(futures::stream::iter(chunks))
            .build()
            .unwrap();

        // Streams do not have a known content length.
        assert!(response.headers().get(CONTENT_LENGTH).is_none());
        assert_eq!(block_on(response.into_body().into_text()).unwrap(), "hello streaming world");
    }

    #[test]
    fn bytes_body_ok() {
        let builder = HttpBodyBuilder::new_fake();

        let response = HttpResponseBuilder::new_fake()
            .bytes(BytesView::copied_from_slice(b"hello", &builder))
            .build()
            .unwrap();

        assert_eq!(response.headers().get_value_or(CONTENT_LENGTH, 0), 5);
        assert!(response.headers().get(CONTENT_TYPE).is_none());
        assert_eq!(block_on(response.into_body().into_bytes()).unwrap(), b"hello");
    }

    #[test]
    fn empty_body_ok() {
        let response = HttpResponseBuilder::new_fake().build().unwrap();

        assert_eq!(response.headers().get_value_or(CONTENT_LENGTH, -1), 0);
        assert!(response.headers().get(CONTENT_TYPE).is_none());
        assert_eq!(block_on(response.into_body().into_bytes()).unwrap().len(), 0,);
    }

    #[test]
    fn content_length_set_to_zero_when_body_has_no_length() {
        // Create a body without a known content length
        let body = HttpBodyBuilder::new_fake().empty();
        let response = HttpResponseBuilder::new_fake().body(body).build().unwrap();

        // An empty body has a Content-Length value of 0.
        assert_eq!(response.headers().get_value_or(CONTENT_LENGTH, -1), 0);
    }

    #[test]
    fn bytes_with_different_data() {
        let data = b"binary data";
        let payload = BytesView::copied_from_slice(data, &HttpBodyBuilder::new_fake());

        let response = HttpResponseBuilder::new_fake().bytes(payload).build().unwrap();

        assert_eq!(response.headers().get_value_or(CONTENT_LENGTH, 0), data.len() as u64);
    }

    #[derive(Serialize, Debug)]
    struct JsonData {
        id: u32,
    }

    #[test]
    fn extension_attaches_to_response() {
        #[derive(Clone, Debug, PartialEq)]
        struct RequestId(String);

        let response = HttpResponseBuilder::new_fake()
            .status(200)
            .extension(RequestId("req-123".to_string()))
            .build()
            .unwrap();

        let id = response.extensions().get::<RequestId>().expect("extension should be present");
        assert_eq!(id.0, "req-123");
    }

    #[test]
    fn extension_with_multiple_types() {
        #[derive(Clone, Debug)]
        struct RequestId(String);
        #[derive(Clone, Debug)]
        struct TraceId(u64);

        let response = HttpResponseBuilder::new_fake()
            .status(200)
            .extension(RequestId("req-456".to_string()))
            .extension(TraceId(12345))
            .build()
            .unwrap();

        let request_id = response.extensions().get::<RequestId>().unwrap();
        let trace_id = response.extensions().get::<TraceId>().unwrap();

        assert_eq!(request_id.0, "req-456");
        assert_eq!(trace_id.0, 12345);
    }
}
