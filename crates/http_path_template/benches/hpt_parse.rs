// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Per-annotation cost of [`PathTemplate::parse`] when building a route table.
//! Run `cargo bench --bench hpt_parse` for timing, allocations and, on Linux,
//! Callgrind instruction and branch counts.

use std::fmt::Write;
use std::hint::black_box;
use std::sync::LazyLock;

use criterion::{BenchmarkId, Criterion};
#[cfg(target_os = "linux")]
use gungraun::{Callgrind, LibraryBenchmarkConfig};
use http_path_template::{Grammar, ParseError, PathTemplate};

const STRICT: Grammar = Grammar::new();
const EXTENDED: Grammar = STRICT.with_segment_affixes();

static MANY_SEGMENTS: LazyLock<String> = LazyLock::new(|| {
    let mut path = String::new();
    for i in 0..200 {
        write!(path, "/seg{i}").expect("writing to a String cannot fail");
    }
    path
});

macro_rules! parse_cases {
    ($(($case:ident, $template:expr, $grammar:ident)),+ $(,)?) => {
        #[metabench::benchmark(PARSE, "hpt_parse", "parse")]
        $(#[bench::$case($template, $grammar)])+
        fn parse(template: &'static str, grammar: Grammar) -> Result<PathTemplate<'static>, ParseError> {
            PathTemplate::parse(black_box(template), black_box(grammar))
        }

        fn criterion_benchmarks(criterion: &mut Criterion) {
            let mut group = criterion.benchmark_group(PARSE.group_name());
            $(
                group.bench_function(BenchmarkId::new(PARSE.benchmark_name(), stringify!($case)), |b| {
                    let template = $template;
                    b.iter(|| parse(template, $grammar));
                });
            )+
            group.finish();
        }
    };
}

parse_cases!(
    (root, "/", STRICT),
    (single_literal, "/a", STRICT),
    (literal_only, "/v1/shelves/books/list", STRICT),
    (many_segments, MANY_SEGMENTS.as_str(), STRICT),
    (variables, "/v1/shelves/{shelf}/books/{book}", STRICT),
    (rest_wildcard, "/v1/{name=books/**}", STRICT),
    (misplaced_rest, "/v1/{name=books/**/cover}", STRICT),
    (
        deep_rest,
        "/v1/{name=projects/*/locations/*/publishers/*/shelves/*/books/**}",
        STRICT
    ),
    (
        deep_misplaced_rest,
        "/v1/{name=projects/*/locations/*/publishers/*/shelves/*/books/**/cover}",
        STRICT
    ),
    (verb, "/v1/shelves/{shelf}/books/{book}:archive", STRICT),
    (affix, "/v1/files/{name}.json", EXTENDED),
    (invalid, "/a/**/b", STRICT),
);

#[cfg(target_os = "linux")]
metabench::main!(
    criterion = criterion_benchmarks,
    gungraun = {
        config = LibraryBenchmarkConfig::default().tool(Callgrind::with_args(["--branch-sim=yes"]));
    },
    benchmarks = [PARSE],
);

#[cfg(not(target_os = "linux"))]
metabench::main!(criterion = criterion_benchmarks, benchmarks = [PARSE]);
