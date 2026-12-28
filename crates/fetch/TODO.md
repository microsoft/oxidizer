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

## Fallback rustls verifier provider alignment

When `TlsOptions` supplies a custom rustls `CryptoProvider` without a custom server certificate
verifier, `build_tls_backend` currently builds the fallback platform verifier with the default
`aws-lc-rs` provider because `TlsBackendBuilder` only accepts a pre-built verifier and `TlsOptions`
does not expose its configured provider.

Extend `fetch_tls::TlsBackendBuilder` with a verifier-factory API (or equivalent mechanism) so
`fetch` can construct the fallback platform verifier from whichever `CryptoProvider`
`RustlsOptions::build` selects, and add test coverage verifying that the fallback verifier uses the
caller's provider.

This deferral ends when `build_tls_backend` constructs the fallback platform verifier with the
selected `CryptoProvider` and tests verify the verifier's provider matches the caller's selection.

