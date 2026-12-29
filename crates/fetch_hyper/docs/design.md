# Hyper transport memory

The application supplies the `HttpBodyBuilder` when it creates a
`HyperTransportBuilder`. That builder supplies the memory provider, clock, and
response-body policies for the transport.

The Hyper transport does not create a general-purpose memory provider. It
copies the supplied body builder into each constructed response path. Clones
of the body builder preserve the provider selected by the application.

Transport option setters configure connections, HTTP versions, and telemetry.
They do not replace the body builder's memory policy.

# Transport error recoverability

An explicit `HttpError` recovery classification takes precedence over
transport-specific causes. This preserves classifications assigned by callers
and higher layers.

The Hyper transport classifies transient Hyper lifecycle failures, retryable
I/O error kinds, remote HTTP/2 `RST_STREAM(REFUSED_STREAM)`, Hyper's bare
`REFUSED_STREAM` representation from a request-body reset, and remote graceful
`GOAWAY(NO_ERROR)` as retryable. It finds retryable I/O errors inside both
`hyper::Error` and `h2::Error`. All other HTTP/2 protocol and local errors are
not retryable.

`RecoveryInfo::retry()` reports a transient transport failure. It does not
promise that the peer did not process a request. The HTTP replay policy in
`seatbelt_http`, as used by `fetch`, decides whether a non-idempotent request
can be replayed.
