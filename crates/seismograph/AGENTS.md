# Seismograph API construction

- Public data-model constructors accept fields that do not have a meaningful
  domain default.
- Do not derive `Default` for domain identities without a meaningful empty or
  zero identity.
- Configure defaultable fields through consuming setters.
- Name each setter after its field. Do not use a `with_` prefix.
- A setter for `Option<T>` accepts `T` and stores `Some(value)`.
- Keep constructors and setters `const` when their field types permit it.
- Use the consuming setters when constructing public telemetry models. Mutate a
  public field directly only when changing an existing value is the behavior
  under test.
- Use stored `insta` snapshots for verbose, stable structured output. Keep direct
  assertions for invariants, validation errors, wire bytes, and individual
  numeric fields.
