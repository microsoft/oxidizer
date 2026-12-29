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
I/O, HTTP/2, and Hyper errors. It recurses through other source values. Hyper
and HTTP/2 handlers inspect their nested I/O causes. The handler returns
retryable recovery for supported transient causes and permanent recovery for
unrecognized Hyper or HTTP/2 failures. A source chain with no recognized
transport error remains unknown.
