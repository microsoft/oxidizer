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
I/O error kinds, and selected remote HTTP/2 failures as retryable. It classifies
remote `RST_STREAM` errors with `REFUSED_STREAM`, `INTERNAL_ERROR`,
`ENHANCE_YOUR_CALM`, or `CANCEL` as retryable. It classifies remote `GOAWAY`
errors with `NO_ERROR`, `INTERNAL_ERROR`, `ENHANCE_YOUR_CALM`, or
`SETTINGS_TIMEOUT` as retryable. It also classifies bare representations of
`REFUSED_STREAM`, `INTERNAL_ERROR`, `ENHANCE_YOUR_CALM`, or `CANCEL` as
retryable because Hyper uses them when it observes a reset while piping a
request body. The transport finds retryable I/O errors inside both
`hyper::Error` and `h2::Error`.

All other HTTP/2 failures are permanent. This includes `NO_ERROR` resets;
protocol, flow-control, frame-size, and compression errors; closed streams;
connection and security errors; HTTP/1.1 migration; `GOAWAY` reasons such as
`REFUSED_STREAM` and `CANCEL`; unknown reasons; and local resets or
`GOAWAY` errors.

`RecoveryInfo::retry()` reports a transient transport failure. It does not
promise that the peer did not process a request. The HTTP replay policy in
`seatbelt_http`, as used by `fetch`, decides whether a non-idempotent request
can be replayed.
