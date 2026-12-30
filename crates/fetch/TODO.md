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

## Connection orchestration and DNS/transport layering

Before `fetch` 1.0 stabilization, decide how Domain Name System (DNS) resolution, connection
racing, and multi-protocol transport orchestration fit into the client and transport boundaries.
The current bundled Hyper/Arty path resolves names and races TCP addresses below TLS and HTTP.

Happy Eyeballs is one motivating scenario among broader unknown unknowns. Full Happy Eyeballs
v2 (RFC 8305) recommends asynchronous, independent record-level DNS queries. Later designs must
also account for QUIC/HTTP/3 versus TCP+TLS racing, HTTPS/SVCB service binding records, and Encrypted Client Hello
(ECH) retries. See [the stabilization question](docs/stabilization.md#9-connection-orchestration-and-transport-layer-boundaries)
and the [`fetch` design](docs/design.md).

This deferral ends when the `fetch` 1.0 stabilization design decides how DNS resolution,
connection racing, and multi-protocol transport orchestration fit into the client and transport
boundaries—or explicitly scopes the redesign out of 1.0 while preserving an evolvable
boundary—and the design and stabilization documents record that decision.

