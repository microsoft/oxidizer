# HTTP load-testing design

The load client and server run in separate processes. This separation keeps traffic generation and server resource use distinct.

The client owns arrival control, request execution, response validation, latency measurement, and CSV output. The server owns the application routes and optional downstream requests.

The suite compares equivalent workloads across independent clients and serving stacks. A client must reject unsupported protocol or pipeline combinations. It must not silently select another combination.

Closed-loop runs wait for a response before the next request. Constant-rate runs schedule arrivals independently of response time. Reports keep offered rate and completion rate separate.

Warmup completes before measured requests start. Client and server process measurements cover the measured request window. Results report unavailable counters as unavailable, not as zero.

The Rust client uses `fetch-with-tokio` by default. It also supports Reqwest on Tokio, Reqwest on Arty, and WinHTTP on Arty for Windows. The Rust server uses Axum on Tokio. Rust TLS uses rustls with AWS-LC.

The .NET client provides a comparable subset of the Rust client. The .NET server supports Kestrel and Windows HTTP.sys. The two implementations use one CSV schema and shared conformance fixtures.

The launcher preserves explicit platform limits. Linux Rust binaries build only on a matching Linux host architecture.
