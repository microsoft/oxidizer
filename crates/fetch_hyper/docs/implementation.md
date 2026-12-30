# Hyper transport memory implementation

`HyperTransportBuilder::new` receives and stores a complete `HttpBodyBuilder`.
Its `build` method clones that value and passes it to `build_hyper_handler`.
No constructor fallback allocates a memory provider.

Construct the body builder with the required provider and body options before
passing it to `HyperTransportBuilder::new`.

The `fetch` Tokio transport builds one body builder from `TokioDeps::memory`
and passes it to this constructor. This keeps one application-selected
provider across request and response body paths.

# Recoverability detection

`detect_recoverability` first walks the source chain for an `HttpError` with a
known recovery classification. The first known `HttpError` value wins.

If the first pass finds no explicit classification, the second pass checks
I/O, HTTP/2, and Hyper errors. It recurses through other source values.
`from_hyper_error` checks Hyper lifecycle predicates (`is_canceled`,
`is_timeout`, `is_closed`, and `is_body_write_aborted`) before inspecting
`error.source()`. `from_h2_error` checks `error.get_io()` before checking
HTTP/2 reasons.

The HTTP/2 handler classifies remote `RST_STREAM` errors with `REFUSED_STREAM`,
`INTERNAL_ERROR`, `ENHANCE_YOUR_CALM`, or `CANCEL` as retryable. It classifies
remote `GOAWAY` errors with `NO_ERROR`, `INTERNAL_ERROR`,
`ENHANCE_YOUR_CALM`, or `SETTINGS_TIMEOUT` as retryable. It applies the reset
allowlist to bare reasons because Hyper can lose provenance while handling a
request body. Local errors and all other reasons are permanent, including
`NO_ERROR` resets, protocol and framing errors, `STREAM_CLOSED`, connection
and security errors, unsupported HTTP/1.1 migration, non-transient `GOAWAY`
reasons, and unknown reasons.

The handler returns permanent recovery for unrecognized Hyper or HTTP/2
failures. A source chain with no recognized transport error remains unknown.
