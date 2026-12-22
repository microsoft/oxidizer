# Deferred fetch work

## Fallible TLS client construction

`HttpClientBuilder::build()` currently panics when TLS verifier initialization or TLS backend
construction fails.

Plan the shared `HttpClientBuilder::build()` API change that returns TLS setup errors for every
bundled transport. The change should propagate recoverable verifier and backend errors for both
Arty and Tokio clients without creating a runtime-specific error contract. It must also define the
failure policy for TLS setup on the first cold Arty relocation, when a destination worker does not
have a cached transport partition.

This deferral ends when initial client construction and first cold Arty relocation both report TLS
setup failures through the intended error boundary, and the Arty and Tokio construction
documentation no longer needs to describe these initialization panics.
