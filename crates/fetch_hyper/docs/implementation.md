# Hyper transport memory implementation

`HyperTransportBuilder::new` receives and stores a complete `HttpBodyBuilder`.
Its `build` method clones that value and passes it to `build_hyper_handler`.
No constructor fallback allocates a memory provider.

Construct the body builder with the required provider and body options before
passing it to `HyperTransportBuilder::new`.

The `fetch` Tokio transport builds one body builder from `TokioDeps::memory`
and passes it to this constructor. This keeps one application-selected
provider across request and response body paths.
