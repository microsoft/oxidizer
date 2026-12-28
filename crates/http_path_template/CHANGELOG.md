# Changelog

All notable changes to this project are documented here.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.2.5] - 2026-12-09

- Update test coverage and test naming.

## [0.2.4] - 2026-11-24

- Expand grammar, canonical rendering, percent-encoding, and parser-boundary regression coverage.

## [0.2.3] - 2026-11-02

- Update the Gungraun requirement for benchmarks. Path-template APIs and matching behavior do not
  change.
- Update the development requirement for `gungraun` from `=0.19.4` to `=0.20.0`.

## [0.2.2] - 2026-10-20

- Refresh published documentation and inherited package metadata.

## [0.2.1] - 2026-09-10

### Maintenance

- Adjust coverage and mutation-test annotations for the existing `no_std`
  backtrace fallback. The parser API and behavior are unchanged.

## [0.2.0] - 2026-07-22

### Added

- Initial release of `http_path_template`, a dependency-free parser for the
  `google.api.http` path-template grammar.
- `PathTemplate::parse` validates a template string and exposes its structure
  via `PathTemplate::segments` and `PathTemplate::verb`.
- `Segment` and `Variable` model the parsed abstract syntax tree (literals, `*`,
  `**`, and `{field.path=sub-template}` variable bindings).
- `ParseError` reports every structural parse failure, with `is_*` predicates to
  categorize it.
