// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

/// The scheme that a server gives the requests of a connection, for an HTTP request extension.
///
/// An HTTP/1.1 request usually names only a path, so its URI has no scheme.
/// [RFC 9112, section 3.3](https://www.rfc-editor.org/rfc/rfc9112#section-3.3) gives the scheme of such a request:
/// the scheme fixed in the configuration of the server, if it has one, else `https` if the request came over a TLS
/// connection and `http` if it did not.
///
/// A server inserts this value into the extensions of each request that it accepts, so that middleware, such as
/// [`http_telemetry`](https://docs.rs/http_telemetry), can tell the scheme of a request whose URI has none.
///
/// # Example
///
/// ```
/// use http::Request;
/// use http_extensions::ConnectionScheme;
///
/// // The server accepted the request over a connection without TLS.
/// let mut request = Request::get("/books/1")
///     .body(())
///     .expect("the request has a valid URI");
/// request.extensions_mut().insert(ConnectionScheme::Http);
///
/// assert_eq!(
///     request.extensions().get::<ConnectionScheme>(),
///     Some(&ConnectionScheme::Http)
/// );
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ConnectionScheme {
    /// The scheme `http`: the configuration of the server fixes it, or the connection does not use TLS.
    Http,
    /// The scheme `https`: the configuration of the server fixes it, or the connection uses TLS.
    Https,
}
