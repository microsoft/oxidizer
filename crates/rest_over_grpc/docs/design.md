# REST mapping and OpenAPI output

## Request mapping

Use `ServiceDefinition::from_fds` when the protobuf descriptors are available.
The generator reads each annotated RPC's bindings and request type. It can
then distinguish field aliases from literal map keys and reject ambiguous
names at build time. For example, `book_id` and `bookId` can name the same
field, but they remain different keys in a map.

Manual registrations specify routes and Rust types without a descriptor.
They rely on the usual snake-case and lower-camel-case field spellings, and
cannot identify map keys. See [request mapping] for precedence and limits,
[ServiceDefinition] for naming restrictions, and [DescriptorOptions] for
external request types.

## OpenAPI output

With `build-openapi` and document metadata enabled, `Generator::generate`
returns an independent document for each descriptor-backed service.
`Generator::write` instead writes one `{module}.openapi.json` for all such
services in a module. A manual registration contributes no schema.

In a combined document, equivalent paths share parameter names and operation
IDs are unique. Adding an alias that sorts before the primary route does
not change the primary operation ID. Conflicting operations or incompatible component schemas
prevent generation. Bindings that OpenAPI cannot represent, such as
multi-segment captures, still work at runtime. They appear in
`x-rest-over-grpc-omitted-operations` rather than `paths`.

See [OpenApiInfo] and the [runnable example] for configuration and output.

[request mapping]: https://docs.rs/rest_over_grpc/latest/rest_over_grpc/transcoding/index.html#request-mapping
[ServiceDefinition]: https://docs.rs/rest_over_grpc/latest/rest_over_grpc/build/struct.ServiceDefinition.html
[DescriptorOptions]: https://docs.rs/rest_over_grpc/latest/rest_over_grpc/build/struct.DescriptorOptions.html#method.extern_path
[OpenApiInfo]: https://docs.rs/rest_over_grpc/latest/rest_over_grpc/build/struct.OpenApiInfo.html
[runnable example]: https://github.com/microsoft/oxidizer/blob/main/crates/rest_over_grpc_examples/examples/build/openapi_document.rs
