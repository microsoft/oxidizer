# Mimalloc collection system validation

`mimalloc_collect_validation` proves that `Rallocator::collect()` releases unused Mimalloc backing memory on Windows and Linux while live allocations remain valid.
Backing memory stores allocation data in RAM or swap.
A simulated collection request or an allocator counter cannot prove that the operating system releases it.

This executable is system validation, not an ordinary `cargo test` target.
Its explicit Cargo example registration uses the existing Anvil example runner.
The default runner builds it without execution because native inspection does not support macOS.
Required repository checks explicitly run it on Windows and Linux.
It is not a benchmark, an application setup example, or a guarantee that every process allocation will release memory.

## Host prerequisites and isolation

The host needs the repository Rust toolchain, its dependencies, and enough address space and memory for the scenario.
Four workers touch a total of 128 MiB during the burst.
Later phases use bounded small-block allocations and a live allocation.

Windows needs native `VirtualQuery` support.
Linux needs `CONFIG_PROC_PAGE_MONITOR`, readable `/proc/self/pagemap`, and a working OS page-size query.
The validator reads only present and swapped status flags.
It does not need privileged page-frame numbers, root access, locked pages, or disabled swap.
Restricted containers can lack these prerequisites.

One fresh process owns every scenario allocation and worker.
The harness uses System while scenario data uses this linked Mimalloc instance.
Barriers synchronize the worker burst, and the process joins workers before collection.
A fresh thread without a Mimalloc heap collects the freed burst's shared backing.
The calling thread then exercises collection of its own cached pages and remote frees.
No other allocator test shares its address space.
The validator never reads allocation data after freeing it.
It creates no input files or services.
Process exit releases process-local metadata and reservations.

## Evidence and execution

The validator observes backing at the same sampled addresses before and after collection.
Windows samples must lose `MEM_COMMIT`.
Linux private-anonymous samples must lose both present and swapped flags.
Swapped data still counts as retained backing.
The scenario checks burst release, caller-local and remote-free backing, complete huge-page groups, repeated collection calls, and every live-data byte.

The ordinary public-API test in `tests/mimalloc.rs` keeps patterned live data across repeated collection and later allocation.
It uses no OS inspection, timing, or address assumptions.
The collector library is fully measured under the 100% production coverage gate.
Only this separately compiled nonproduction executable uses `coverage(off)` during coverage collection.
Called library functions remain measured.
Only native execution proves backing release.

Run the native executable directly:

```shell
cargo run --locked --package rallocator --example mimalloc_collect_validation
```

Run it through the existing bounded Anvil runner:

```shell
just anvil-examples --package rallocator --example mimalloc_collect_validation
```

The runner builds the target first, then applies a 30-second safety limit to each `cargo run` invocation.
The scenario uses bounded work and loops.
A deadline hit is a failed validation, not evidence of release.
The executable prints `Mimalloc native release validation passed.` only after every assertion passes.

Unavailable inspection, failed allocation, unsupported platforms, and failed assertions produce failure, not a skipped assertion or successful empty run.
Do not weaken permissions or change host paging settings to make the executable pass.
Preserve the diagnostic if a host lacks a prerequisite.

Required Windows/Linux x64 and ARM repository jobs run this executable through the explicit `anvil-examples` command above.
The required macOS jobs exercise default example selection without executing this Windows/Linux-only validator.
Compilation and a zero-test harness result do not execute the native assertions.
