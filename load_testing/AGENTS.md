# HTTP load-testing agent guide

The Rust load client lives in `crates/http_load_client`. The Rust server lives in `crates/http_load_server`. Shared Rust models live in `crates/http_load_models`.

The .NET client, server, models, and tests live in the matching directories under `dotnet`.

Keep all client rows and script capabilities aligned with the executable contracts:

| Client | Binary | Platform |
|---|---|---|
| `fetch-with-tokio` | Rust `http_load_client` | Windows and Linux |
| `arty-with-winhttp` | Rust `http_load_client` | Windows |
| `reqwest-with-arty` | Rust `http_load_client` | Windows and Linux |
| `reqwest` | Rust `http_load_client` | Windows and Linux |
| `dotnet` | .NET `http_load_client_dotnet` | Windows and Linux |

The Rust client supports `minimal` and `standard` request pipelines. The .NET client supports only the `minimal` pipeline. WinHTTP owns compression negotiation and supports only the `none` launcher value.

The Rust server supports only `axum`. The .NET server supports `kestrel` and `httpsys`. Rust certificates use PEM files through `generate-cert.ps1`. The .NET server uses ASP.NET Core development certificates or the existing HTTP.sys binding.

The Rust and .NET clients share the CSV schema in `load_testing/test_data/http-client-csv-conformance.json`. Change the conformance fixture, both implementations, and `verify-cli-contract.ps1` together when the schema changes.

Do not add `load_testing` back to a nested Cargo workspace. The root workspace discovers the three Rust crates under `crates`.

Use `client.ps1 -OutputDir <path>` for each isolated invocation. Do not depend on the default results directory when a caller may repeat a warm run.

The manual Azure environment lives under `load_testing/environment/manual`. Keep organization-specific subscription IDs, tenant IDs, group names, domains, and account addresses out of that directory.
