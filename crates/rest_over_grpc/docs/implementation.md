# Descriptor processing

## Request validation and query lookups

The generator visits singular messages and map values first. Each message
gets one ID, so recursive fields can refer back to an existing lookup. This
pass checks for ambiguous field names and rejects JSON names containing `.`,
which separates query path segments.

Query paths cannot enter list elements, but JSON bodies can. A second pass
checks the remaining list subtrees for ambiguous field names without emitting
query lookups or restricting dots. Order matters: a type used both as a list
element and as a singular field needs a lookup even if the list occurs first.

The [descriptor tests] cover both boundaries in
`map_values_and_list_elements_are_checked_for_conflicting_request_names`
and `list_only_messages_do_not_generate_query_lookups`.

## Combining OpenAPI documents

`Generator::write` combines service models by module before rendering JSON.
For example, `GET /books/{id}` and `PUT /books/{name}` belong to one path.
The merge reconciles their parameter names and rejects a second operation
with the same verb and path. It also checks shared component definitions.

The generator records each binding's position before sorting paths or
omitting unrepresentable routes. The primary keeps the RPC name, and
additional bindings use `.2`, `.3`, and so on in declaration order. Only
the combined model can tell which RPC names occur in multiple services.
Those IDs also get a fully qualified service prefix. Rendering finishes
before the first file write, so a conflict leaves existing output untouched.

[descriptor tests]: https://github.com/microsoft/oxidizer/blob/main/crates/rest_over_grpc/src/build/descriptor.rs
