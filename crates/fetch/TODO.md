# Deferred fetch work

## Fallible TLS client construction

`HttpClientBuilder::build()` currently panics when TLS verifier initialization or TLS backend
construction fails.

Plan the shared `HttpClientBuilder::build()` API change that returns TLS setup errors for every
bundled transport. The change should propagate recoverable verifier and backend errors for both
Arty and Tokio clients without creating a runtime-specific error contract.

This deferral ends when `build()` returns TLS setup errors and the Arty and Tokio construction
documentation no longer needs to describe these initialization panics.
