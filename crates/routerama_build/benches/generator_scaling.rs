// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Static generator and full `#[resolver]` macro-expansion scaling benchmarks.

#![allow(missing_docs, reason = "benchmark code needs no API documentation")]
#![allow(
    clippy::needless_pass_by_value,
    reason = "gungraun benchmark inputs are passed and returned by value by the framework"
)]
#![expect(
    clippy::exit,
    clippy::missing_docs_in_private_items,
    unused_qualifications,
    reason = "Triggered by Gungraun macro expansion (emitted for every platform; Gungraun itself only runs on Linux). Upstream tracking issues are pending."
)]

use std::fmt::Write as _;
use std::hint::black_box;
use std::time::Duration;

use criterion::{BatchSize, BenchmarkId, Criterion};
use gungraun::{Callgrind, LibraryBenchmarkConfig};
use http_path_template::{Grammar, PathTemplate};
use proc_macro2::TokenStream;
use routerama_build::macro_impl::resolver;
use routerama_build::{Generator, Route};

#[derive(Clone, Copy)]
enum RouteShape {
    Literal,
    Capture,
    Affix,
}

impl RouteShape {
    const fn group(self) -> &'static str {
        match self {
            Self::Literal => "literals",
            Self::Capture => "captures",
            Self::Affix => "affixes",
        }
    }

    fn path(self, index: usize) -> String {
        match self {
            Self::Literal => format!("/generated/group-{}/{item}", index / 32, item = index % 32),
            Self::Capture => format!("/generated/group-{index}/items/{{item}}"),
            Self::Affix => format!("/generated/group-{index}/item-{{item}}.json"),
        }
    }
}

#[derive(Clone, Copy)]
enum ExpansionShape {
    Literal,
    Capture,
    Affix,
    Dynamic,
}

impl ExpansionShape {
    const fn group(self) -> &'static str {
        match self {
            Self::Literal => "literals",
            Self::Capture => "captures",
            Self::Affix => "affixes",
            Self::Dynamic => "dynamic",
        }
    }
}

fn generator(route_count: usize, shape: RouteShape) -> Generator {
    let mut generator = Generator::new("GeneratedRoute", false);
    generator.full_api(false);
    generator.add_all((0..route_count).map(|index| {
        let path = shape.path(index);
        Route::new(
            format!("Route{index}"),
            "GET",
            PathTemplate::parse(&path, Grammar::default().with_segment_affixes()).expect("generated benchmark route is valid"),
        )
    }));
    generator
}

fn build_resolver_input(route_count: usize, shape: ExpansionShape) -> TokenStream {
    let mut source = String::with_capacity(route_count * 64 + 64);
    match shape {
        ExpansionShape::Literal | ExpansionShape::Dynamic => {
            source.push_str("enum GeneratedRoute {\n");
        }
        ExpansionShape::Capture | ExpansionShape::Affix => {
            source.push_str("enum GeneratedRoute<'p> {\n");
        }
    }
    for index in 0..route_count {
        match shape {
            ExpansionShape::Literal => {
                let _ = writeln!(
                    source,
                    "    #[route(GET, \"/generated/group-{}/{}\")]\n    Route{index},",
                    index / 32,
                    index % 32
                );
            }
            ExpansionShape::Capture => {
                let _ = writeln!(
                    source,
                    "    #[route(GET, \"/generated/group-{index}/items/{{item}}\")]\n    Route{index} {{ item: &'p str }},",
                );
            }
            ExpansionShape::Affix => {
                let _ = writeln!(
                    source,
                    "    #[route(GET, \"/generated/group-{index}/item-{{item}}.json\")]\n    Route{index} {{ item: &'p str }},",
                );
            }
            ExpansionShape::Dynamic => {
                let _ = writeln!(source, "    Route{index},");
            }
        }
    }
    source.push_str("}\n");
    let tokens: TokenStream = source.parse().expect("generated benchmark enum parses as TokenStream");
    verify_expansion(&tokens, route_count, shape);
    tokens
}

fn verify_expansion(tokens: &TokenStream, route_count: usize, shape: ExpansionShape) {
    let expanded = resolver(TokenStream::new(), tokens.clone()).to_string();
    assert!(!expanded.contains("compile_error"), "benchmark input must expand cleanly");
    assert!(
        expanded.contains("impl :: routerama :: Resolver"),
        "expansion must emit Resolver implementation"
    );
    assert!(
        expanded.contains("impl :: routerama :: RouteTable"),
        "expansion must emit RouteTable implementation"
    );
    if matches!(shape, ExpansionShape::Dynamic) {
        let last_method = format!("fn add_route{}", route_count - 1);
        assert!(
            expanded.contains(&last_method),
            "dynamic expansion must emit builder method `{last_method}`"
        );
    }
}

fn callgrind_config() -> LibraryBenchmarkConfig {
    let mut config = LibraryBenchmarkConfig::default();
    config.tool(Callgrind::with_args(["--branch-sim=yes", "--cache-sim=yes"]));
    config
}

fn criterion_benchmarks(c: &mut Criterion) {
    for shape in [RouteShape::Literal, RouteShape::Capture, RouteShape::Affix] {
        let mut group = c.benchmark_group(format!("generator_scaling/{}", shape.group()));
        group.sample_size(10);
        group.measurement_time(Duration::from_secs(3));
        for route_count in [50, 500, 5_000] {
            let generator = generator(route_count, shape);
            group.bench_with_input(BenchmarkId::from_parameter(route_count), &generator, |b, generator| {
                b.iter(|| black_box(generator.generate()));
            });
        }
        group.finish();
    }

    for shape in [
        ExpansionShape::Literal,
        ExpansionShape::Capture,
        ExpansionShape::Affix,
        ExpansionShape::Dynamic,
    ] {
        let mut group = c.benchmark_group(format!("resolver_expansion/{}", shape.group()));
        group.sample_size(10);
        group.measurement_time(Duration::from_secs(3));
        for route_count in [50, 500, 5_000] {
            let input = build_resolver_input(route_count, shape);
            group.bench_with_input(BenchmarkId::new(route_count.to_string(), "run"), &input, |b, input| {
                b.iter_batched(
                    || input.clone(),
                    |tokens| black_box(resolver(TokenStream::new(), black_box(tokens))),
                    BatchSize::SmallInput,
                );
            });
        }
        group.finish();
    }
}

#[metabench::benchmark(RESOLVER_EXPANSION_LITERALS_50, "resolver_expansion/literals", "50")]
#[bench::run(build_resolver_input(50, ExpansionShape::Literal))]
fn resolver_expansion_literals_50(input: TokenStream) -> TokenStream {
    black_box(resolver(TokenStream::new(), black_box(input)))
}

#[metabench::benchmark(RESOLVER_EXPANSION_LITERALS_500, "resolver_expansion/literals", "500")]
#[bench::run(build_resolver_input(500, ExpansionShape::Literal))]
fn resolver_expansion_literals_500(input: TokenStream) -> TokenStream {
    black_box(resolver(TokenStream::new(), black_box(input)))
}

#[metabench::benchmark(RESOLVER_EXPANSION_LITERALS_5000, "resolver_expansion/literals", "5000")]
#[bench::run(build_resolver_input(5_000, ExpansionShape::Literal))]
fn resolver_expansion_literals_5000(input: TokenStream) -> TokenStream {
    black_box(resolver(TokenStream::new(), black_box(input)))
}

#[metabench::benchmark(RESOLVER_EXPANSION_CAPTURES_50, "resolver_expansion/captures", "50")]
#[bench::run(build_resolver_input(50, ExpansionShape::Capture))]
fn resolver_expansion_captures_50(input: TokenStream) -> TokenStream {
    black_box(resolver(TokenStream::new(), black_box(input)))
}

#[metabench::benchmark(RESOLVER_EXPANSION_CAPTURES_500, "resolver_expansion/captures", "500")]
#[bench::run(build_resolver_input(500, ExpansionShape::Capture))]
fn resolver_expansion_captures_500(input: TokenStream) -> TokenStream {
    black_box(resolver(TokenStream::new(), black_box(input)))
}

#[metabench::benchmark(RESOLVER_EXPANSION_CAPTURES_5000, "resolver_expansion/captures", "5000")]
#[bench::run(build_resolver_input(5_000, ExpansionShape::Capture))]
fn resolver_expansion_captures_5000(input: TokenStream) -> TokenStream {
    black_box(resolver(TokenStream::new(), black_box(input)))
}

#[metabench::benchmark(RESOLVER_EXPANSION_AFFIXES_50, "resolver_expansion/affixes", "50")]
#[bench::run(build_resolver_input(50, ExpansionShape::Affix))]
fn resolver_expansion_affixes_50(input: TokenStream) -> TokenStream {
    black_box(resolver(TokenStream::new(), black_box(input)))
}

#[metabench::benchmark(RESOLVER_EXPANSION_AFFIXES_500, "resolver_expansion/affixes", "500")]
#[bench::run(build_resolver_input(500, ExpansionShape::Affix))]
fn resolver_expansion_affixes_500(input: TokenStream) -> TokenStream {
    black_box(resolver(TokenStream::new(), black_box(input)))
}

#[metabench::benchmark(RESOLVER_EXPANSION_AFFIXES_5000, "resolver_expansion/affixes", "5000")]
#[bench::run(build_resolver_input(5_000, ExpansionShape::Affix))]
fn resolver_expansion_affixes_5000(input: TokenStream) -> TokenStream {
    black_box(resolver(TokenStream::new(), black_box(input)))
}

#[metabench::benchmark(RESOLVER_EXPANSION_DYNAMIC_50, "resolver_expansion/dynamic", "50")]
#[bench::run(build_resolver_input(50, ExpansionShape::Dynamic))]
fn resolver_expansion_dynamic_50(input: TokenStream) -> TokenStream {
    black_box(resolver(TokenStream::new(), black_box(input)))
}

#[metabench::benchmark(RESOLVER_EXPANSION_DYNAMIC_500, "resolver_expansion/dynamic", "500")]
#[bench::run(build_resolver_input(500, ExpansionShape::Dynamic))]
fn resolver_expansion_dynamic_500(input: TokenStream) -> TokenStream {
    black_box(resolver(TokenStream::new(), black_box(input)))
}

#[metabench::benchmark(RESOLVER_EXPANSION_DYNAMIC_5000, "resolver_expansion/dynamic", "5000")]
#[bench::run(build_resolver_input(5_000, ExpansionShape::Dynamic))]
fn resolver_expansion_dynamic_5000(input: TokenStream) -> TokenStream {
    black_box(resolver(TokenStream::new(), black_box(input)))
}

metabench::main!(
    criterion = criterion_benchmarks,
    groups = {
        RESOLVER_EXPANSION_BENCHMARKS {
            benchmarks = [
                RESOLVER_EXPANSION_LITERALS_50,
                RESOLVER_EXPANSION_LITERALS_500,
                RESOLVER_EXPANSION_LITERALS_5000,
                RESOLVER_EXPANSION_CAPTURES_50,
                RESOLVER_EXPANSION_CAPTURES_500,
                RESOLVER_EXPANSION_CAPTURES_5000,
                RESOLVER_EXPANSION_AFFIXES_50,
                RESOLVER_EXPANSION_AFFIXES_500,
                RESOLVER_EXPANSION_AFFIXES_5000,
                RESOLVER_EXPANSION_DYNAMIC_50,
                RESOLVER_EXPANSION_DYNAMIC_500,
                RESOLVER_EXPANSION_DYNAMIC_5000,
            ],
            gungraun_config = callgrind_config(),
        },
    },
);
