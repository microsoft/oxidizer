// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! The plumbing every metabench suite shares.
//!
//! A benchmark is declared once, as a `#[metabench::benchmark]` function, and
//! [`benchmark!`] applied to it makes that one declaration drive every engine
//! metabench runs:
//!
//! ```ignore
//! #[apply(benchmark!)]
//! #[metabench::benchmark(SLICE, READ_RECORD, "slice")]
//! #[bench::rows_1(args = (ROWS_1), setup = slice_parser, teardown = drop_it)]
//! #[bench::rows_1000(args = (ROWS_1000), setup = slice_parser, teardown = drop_it)]
//! fn slice(state: State) -> (u64, Parser) { /* measured */ }
//! ```
//!
//! - **Gungraun** and the **allocation**, **`perf`** and **`VTune`** probes run the
//!   function as metabench generates it, one native case per `#[bench]`
//!   attribute, with setup and teardown outside the measured region.
//! - **Criterion** runs the very same cases through the very same setup, under
//!   a `BenchmarkId` built from the benchmark's identity, so each of its rows
//!   merges with the native one into a single report row `group/name/case`.
//!
//! Writing the Criterion half by hand would let the two drift apart, and
//! metabench does not warn when they do: a case present on one side only never
//! merges with the other and quietly reports half a row.
//!
//! The function is re-emitted token for token. That is deliberate, not merely
//! tidy: Gungraun names its locals after the spans of the case ids and the
//! setup and teardown paths, and resolves some of them at the attribute's own
//! call site, so every one of those tokens has to come from the same place.
//! Rebuilding the attribute inside this macro would move the call site here
//! and leave the case ids behind in the bench file.
//!
//! For the same reason, a `macro_rules!` that stamps out benchmarks must start
//! every setup path with one of its own tokens: `setup = self::$setup`, never
//! `setup = $setup`. Gungraun 0.20 binds its `__setup` local at the setup
//! path's span, which is its first token's, and a path that starts with a
//! token from the macro's caller lands outside the attribute's hygiene.
//!
//! Included as a module rather than reached through the library for the same
//! reason as `fixture.rs`: a benchmark file is its own crate, and `coseva` must
//! not carry benchmark plumbing in its public surface.
//!
//! `benchmark!` uses Criterion's `SmallInput` batching.
//! Use `benchmark_large!` for large states and `benchmark_per_iteration!` for multi-MiB states.
//! These wrappers keep the native cases unchanged.

/// Mirror a `#[metabench::benchmark]` function's cases into Criterion.
///
/// Apply with `#[apply(benchmark!)]` above the `#[metabench::benchmark]`
/// attribute. Each `#[bench::case(args = (...), setup = ..., teardown = ...)]`
/// becomes the Criterion benchmark `group/name/case`; without any, the
/// function is one Criterion benchmark `group/name` called with no arguments.
/// Setup and teardown fall back to the attribute's `gungraun_setup` and
/// `gungraun_teardown`, as they do under Gungraun.
///
/// Criterion has no teardown hook, so each case runs once through its
/// teardown before it is timed. A teardown that asserts on the result
/// therefore checks the Criterion run too, and the timed iterations drop
/// their results untimed.
macro_rules! benchmark {
    (@scan $batch:ident $benchmark:tt [$($cases:tt)*] #[bench::$case:ident $options:tt] $($rest:tt)*) => {
        benchmark!(@scan $batch $benchmark [$($cases)* $case $options] $($rest)*);
    };
    (@scan $batch:ident [] $cases:tt #[metabench::benchmark $arguments:tt] $($rest:tt)*) => {
        benchmark!(@scan $batch [$arguments] $cases $($rest)*);
    };
    (@scan $batch:ident $benchmark:tt $cases:tt #[$($attribute:tt)*] $($rest:tt)*) => {
        benchmark!(@scan $batch $benchmark $cases $($rest)*);
    };
    (@scan $batch:ident [$arguments:tt] $cases:tt fn $function:ident $($rest:tt)*) => {
        benchmark!(@register $batch $arguments $function $cases);
    };

    (
        @register $batch:ident (
            $identity:ident, $group:ident, $name:literal
            $(, gungraun_config = $config:expr)?
            $(, gungraun_setup = $($setup:ident)::+)?
            $(, gungraun_teardown = $($teardown:ident)::+)?
            $(,)?
        )
        $function:ident [$($cases:tt)*]
    ) => {
        #[expect(
            non_snake_case,
            reason = "the registration shares its benchmark identity's name"
        )]
        mod $identity {
            use super::*;

            pub(super) fn register(criterion: &mut ::criterion::Criterion) {
                let mut group = criterion.benchmark_group($identity.group_name());
                benchmark!(
                    @cases $batch group $identity $function
                    [$($($setup)::+)?] [$($($teardown)::+)?]
                    $($cases)*
                );
                group.finish();
            }
        }
    };

    (@cases $batch:ident $group:ident $identity:ident $function:ident $setup:tt $teardown:tt) => {
        benchmark!(
            @case $batch $group, $identity.benchmark_name(), $function,
            [] $setup, [] $teardown, []
        );
    };
    (
        @cases $batch:ident $group:ident $identity:ident $function:ident $setup:tt $teardown:tt
        $($case:ident $options:tt)+
    ) => {
        $(
            benchmark!(
                @options $batch $group,
                ::criterion::BenchmarkId::new(
                    $identity.benchmark_name(),
                    ::core::stringify!($case),
                ),
                $function, $setup, $teardown, $options
            );
        )+
    };

    (
        @options $batch:ident $group:ident, $id:expr, $function:ident, $setup:tt, $teardown:tt,
        (
            $(args = $arguments:tt)?
            $(, setup = $($case_setup:ident)::+)?
            $(, teardown = $($case_teardown:ident)::+)?
            $(,)?
        )
    ) => {
        benchmark!(
            @case $batch $group, $id, $function,
            [$($($case_setup)::+)?] $setup,
            [$($($case_teardown)::+)?] $teardown,
            [$($arguments)?]
        );
    };

    (
        @case $batch:ident $group:ident, $id:expr, $function:ident,
        $case_setup:tt $setup:tt, $case_teardown:tt $teardown:tt, $arguments:tt
    ) => {{
        let input = || benchmark!(@input $case_setup $setup $arguments);
        benchmark!(
            @teardown $case_teardown $teardown
            crate::support::call($function, input())
        );
        $group.bench_function($id, |bencher| {
            bencher.iter_batched(
                input,
                |input| crate::support::call($function, ::std::hint::black_box(input)),
                ::criterion::BatchSize::$batch,
            );
        });
    }};

    (@input [] [$($setup:tt)+] $arguments:tt) => {
        benchmark!(@input [$($setup)+] [] $arguments)
    };
    (@input [$($setup:tt)+] $fallback:tt [($($argument:expr),* $(,)?)]) => {
        ($($setup)+($($argument),*),)
    };
    (@input [$($setup:tt)+] $fallback:tt []) => {
        ($($setup)+(),)
    };
    (@input [] [] [($($argument:expr),* $(,)?)]) => {
        ($($argument,)*)
    };
    (@input [] [] []) => {
        ()
    };

    (@teardown [] [$($teardown:tt)+] $output:expr) => {
        $($teardown)+($output)
    };
    (@teardown [$($teardown:tt)+] $fallback:tt $output:expr) => {
        $($teardown)+($output)
    };
    (@teardown [] [] $output:expr) => {
        let _ = $output;
    };

    (@with_batch $batch:ident $($item:tt)*) => {
        $($item)*

        benchmark!(@scan $batch [] [] $($item)*);
    };
    ($($item:tt)*) => {
        benchmark!(@with_batch SmallInput $($item)*);
    };
}

#[allow(unused_macros, reason = "only suites with large inputs select this batch size")]
#[expect(
    clippy::allow_attributes,
    reason = "this optional macro can be used or unused depending on the benchmark target"
)]
macro_rules! benchmark_large {
    ($($item:tt)*) => {
        benchmark!(@with_batch LargeInput $($item)*);
    };
}

#[allow(unused_macros, reason = "only suites with multi-MiB inputs select this batch size")]
#[expect(
    clippy::allow_attributes,
    reason = "this optional macro can be used or unused depending on the benchmark target"
)]
macro_rules! benchmark_per_iteration {
    ($($item:tt)*) => {
        benchmark!(@with_batch PerIteration $($item)*);
    };
}

/// Wire a suite's benchmarks into `metabench::main!`.
///
/// Every identity a file declares through [`benchmark!`] must be listed, and
/// listing one is all it takes: its Criterion half is registered and its
/// native half handed to metabench.
macro_rules! suite {
    ($($identity:ident),+ $(,)?) => {
        fn register(criterion: &mut ::criterion::Criterion) {
            $($identity::register(criterion);)+
        }

        metabench::main!(criterion = register, benchmarks = [$($identity),+]);
    };
}

/// Call `function` with a case's prepared arguments, as Gungraun would.
pub(crate) fn call<F: Call<A>, A>(function: F, arguments: A) -> F::Output {
    function.call(arguments)
}

/// A function callable with its arguments packed into a tuple.
pub(crate) trait Call<A> {
    type Output;

    fn call(self, arguments: A) -> Self::Output;
}

macro_rules! impl_call {
    ($($argument:ident: $type:ident),*) => {
        impl<F, R, $($type),*> Call<($($type,)*)> for F
        where
            F: FnOnce($($type),*) -> R,
        {
            type Output = R;

            fn call(self, ($($argument,)*): ($($type,)*)) -> R {
                self($($argument),*)
            }
        }
    };
}

impl_call!();
impl_call!(a: A);
impl_call!(a: A, b: B);
impl_call!(a: A, b: B, c: C);
impl_call!(a: A, b: B, c: C, d: D);
