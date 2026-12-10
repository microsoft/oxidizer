# Mimalloc collection system validation

`mimalloc_collect_validation` proves that `collect_mimalloc()` releases unused backing memory on Windows and Linux while live allocations remain valid.
Backing memory stores allocation data in RAM or swap.
A simulated collection request or an allocator counter cannot prove that the operating system releases it.

This executable is system validation, not an ordinary `cargo test` target.
Its explicit Cargo example registration uses the existing Anvil example runner.
It is not a benchmark, an application setup example, or a guarantee that every process allocation will release memory.
The public collector and allocator defaults remain unchanged.

## Host prerequisites and isolation

The host needs the repository Rust toolchain, its dependencies, and enough address space and memory for the scenario.
Four workers touch a total of 128 MiB during the burst.
Later phases use bounded small-block allocations and a live allocation.

Windows needs native `VirtualQuery` support.
Linux needs `CONFIG_PROC_PAGE_MONITOR`, readable `/proc/self/pagemap`, and a working OS page-size query.
The validator reads only present and swapped status flags.
It does not need privileged page-frame numbers, root access, locked pages, or disabled swap.
The existing Windows/Linux x64 and ARM Anvil runners are the selected hosts.
Their actual executions establish these prerequisites for each published revision.
Arbitrary restricted developer containers are not assumed to provide them.

One fresh process owns every scenario allocation and worker.
The harness uses System while scenario data uses this linked Mimalloc instance.
Barriers synchronize the worker burst, and the process joins workers before collection.
No other allocator test shares its address space.
The validator never reads allocation data after freeing it.
It creates no input files or services.
Process exit releases process-local metadata and reservations.

## Evidence and execution

The validator observes backing at the same sampled addresses before and after collection.
Windows samples must lose `MEM_COMMIT`.
Linux private-anonymous samples must lose both present and swapped flags.
Swapped data still counts as retained backing.
Burst thresholds, caller-local and remote-free assertions, complete huge-page groups, repeated collection calls, and all live-data assertions remain required.
Existing deterministic force, deadline, and collection-budget tests remain ordinary tests in `memory.rs`.

The ordinary public-API test in `tests/mimalloc.rs` keeps patterned live data across repeated collection and later allocation.
It uses no OS inspection, timing, or address assumptions.
The collector library remains fully measured under the unchanged 100% production coverage gate.
Only this separately compiled nonproduction executable uses `coverage(off)` during coverage collection.
This boundary prevents its separately executed assertions from appearing as unexecuted production code when source classification is conservative.
It does not exclude called library functions or skip native execution.
Ordinary coverage proves the live-data API contract, not actual backing release.
The required native run and its success marker remain separate release evidence.

Run the native executable directly:

```shell
cargo run --locked --package rallocator --example mimalloc_collect_validation
```

Run it through the existing bounded Anvil runner:

```shell
just anvil-examples --package rallocator --example mimalloc_collect_validation
```

The runner compiles the target before its 30-second execution safety limit.
The scenario uses bounded work and loops.
A private Windows run completed in about 0.37 seconds, but runtime is not product acceptance.
A deadline hit is a failed validation, not evidence of release.
The executable prints `Mimalloc native release validation passed.` only after every assertion passes.

Unavailable inspection, failed allocation, unsupported platforms, and failed assertions produce failure, not a skipped assertion or successful empty run.
Do not weaken permissions or change host paging settings to make the executable pass.
Preserve the diagnostic if a host lacks a prerequisite.

Implementation runs focused Windows validation locally.
The existing required Windows/Linux x64 and ARM jobs run this target through `anvil-pr-test` and `anvil-examples`.
Quality review must inspect actual target execution and its success marker, not only compilation or a zero-test harness result.
There is no separate runner or post-merge proof.
