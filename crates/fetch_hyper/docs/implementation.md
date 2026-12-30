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

`detect_recoverability` uses a two-pass source-chain walk: the first pass
locates any explicit `HttpError` classification so it takes precedence, and the
second pass inspects transport errors (`std::io::Error`, `h2::Error`, and
`hyper::Error`) and recurses through nested sources.

`from_h2_error` checks `error.get_io()` before inspecting HTTP/2 reasons
because `h2::Error` does not expose wrapped I/O errors through
`Error::source()`. Bare `h2::Error` values (neither `is_go_away()` nor
`is_reset()`) apply the stream-reset allowlist because Hyper loses reset
provenance when observing a peer reset while piping a request body.
