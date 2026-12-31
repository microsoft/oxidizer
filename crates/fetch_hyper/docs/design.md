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

The Hyper transport classifies transient transport failures as retryable:
transient Hyper lifecycle failures, retryable I/O errors (including those
wrapped inside Hyper or HTTP/2 errors), and remote HTTP/2 connection or stream
failures that indicate graceful shutdown, refusal, cancellation, overload, or
transient peer errors.

All other HTTP/2 failures are permanent, including local errors, protocol or
security violations, unsupported version-migration requirements, and
unrecognized reasons.

`RecoveryInfo::retry()` reports a transient transport failure. It does not
promise that the peer did not process a request. The HTTP replay policy in
`seatbelt_http`, as used by `fetch`, decides whether a non-idempotent request
can be replayed. Higher-layer resilience policies, including `seatbelt`'s
circuit breaker in `fetch`, also count `RecoveryInfo::retry()` as a failure
for origin health accounting, even when the replay policy does not retry the
request.
