# Cross-target tests

These commands run the Coseva package tests through QEMU on an x86-64 Linux host.
The AArch64 run tests the NEON (ARM vector instruction) code.
The i686 run tests the 32-bit code.
Emulation tests behavior, not native speed.
Each command limits Cargo build jobs and concurrent tests to two.

If you manage a Debian or Ubuntu host, install the cross compilers, target libraries, and Rust targets:

```sh
sudo apt-get install gcc-aarch64-linux-gnu gcc-i686-linux-gnu \
    libc6-dev-arm64-cross libc6-dev-i386-cross qemu-user
rustup target add aarch64-unknown-linux-gnu i686-unknown-linux-gnu
```

The `CC_*` variables select the C compiler for dependencies such as Criterion.
The Cargo linker variables select the linker for Rust test binaries.
The runner variables select QEMU and the directory that holds the target libraries.

From the repository root, run the AArch64 tests:

```sh
CC_aarch64_unknown_linux_gnu=aarch64-linux-gnu-gcc \
CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc \
CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUNNER="qemu-aarch64 -L /usr/aarch64-linux-gnu" \
INSTA_UPDATE=no CARGO_BUILD_JOBS=2 RUST_TEST_THREADS=2 \
cargo test -p coseva -p coseva_unsafe -p coseva_macros -p coseva_macros_impl -p coseva_tests \
    --all-features --target aarch64-unknown-linux-gnu --no-fail-fast
```

From the repository root, run the i686 tests:

```sh
CC_i686_unknown_linux_gnu=i686-linux-gnu-gcc \
CARGO_TARGET_I686_UNKNOWN_LINUX_GNU_LINKER=i686-linux-gnu-gcc \
CARGO_TARGET_I686_UNKNOWN_LINUX_GNU_RUNNER="qemu-i386 -L /usr/i686-linux-gnu" \
INSTA_UPDATE=no CARGO_BUILD_JOBS=2 RUST_TEST_THREADS=2 \
cargo test -p coseva -p coseva_unsafe -p coseva_macros -p coseva_macros_impl -p coseva_tests \
    --all-features --target i686-unknown-linux-gnu --no-fail-fast
```

If you cannot install packages on a shared host, extract those packages into a private directory.
Point the compiler and linker variables at the extracted executables.
Pass the extracted root as the sysroot (the directory that holds target headers and libraries) in `CFLAGS_*` and `RUSTFLAGS`.
Pass the same sysroot in `RUSTDOCFLAGS`, because Cargo does not pass target `RUSTFLAGS` to doctest builds.
Point the QEMU library prefix at the target directory inside the extracted root.
The shared-host recipes below pass `CARGO_PROFILE_TEST_DEBUG=0` to keep cross-compiled test binaries smaller and linking faster on shared machines; omit that override when you need full debug symbols to diagnose a cross-target failure.

From the repository root, run the AArch64 tests with the extracted toolchain in `target/arm-tools/root`:

```sh
ROOT="$PWD/target/arm-tools/root"
PATH="$ROOT/usr/bin:$PATH" \
LD_LIBRARY_PATH="$ROOT/usr/lib/x86_64-linux-gnu" \
CC_aarch64_unknown_linux_gnu="$ROOT/usr/bin/aarch64-linux-gnu-gcc" \
CFLAGS_aarch64_unknown_linux_gnu="--sysroot=$ROOT" \
CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER="$ROOT/usr/bin/aarch64-linux-gnu-gcc" \
CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS="-C link-arg=--sysroot=$ROOT" \
CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUNNER="$ROOT/usr/bin/qemu-aarch64 -L $ROOT/usr/aarch64-linux-gnu" \
RUSTDOCFLAGS="-C link-arg=--sysroot=$ROOT" \
INSTA_UPDATE=no CARGO_PROFILE_TEST_DEBUG=0 CARGO_BUILD_JOBS=2 RUST_TEST_THREADS=2 \
cargo test -p coseva -p coseva_unsafe -p coseva_macros -p coseva_macros_impl -p coseva_tests \
    --all-features --target aarch64-unknown-linux-gnu --no-fail-fast
```

If the package provides only the versioned compiler, use `i686-linux-gnu-gcc-15`.
From the repository root, run the i686 tests with the extracted toolchain in `target/arm-tools/root`:

```sh
ROOT="$PWD/target/arm-tools/root"
PATH="$ROOT/usr/bin:$PATH" \
LD_LIBRARY_PATH="$ROOT/usr/lib/x86_64-linux-gnu" \
CC_i686_unknown_linux_gnu="$ROOT/usr/bin/i686-linux-gnu-gcc-15" \
CFLAGS_i686_unknown_linux_gnu="--sysroot=$ROOT" \
CARGO_TARGET_I686_UNKNOWN_LINUX_GNU_LINKER="$ROOT/usr/bin/i686-linux-gnu-gcc-15" \
CARGO_TARGET_I686_UNKNOWN_LINUX_GNU_RUSTFLAGS="-C link-arg=--sysroot=$ROOT" \
CARGO_TARGET_I686_UNKNOWN_LINUX_GNU_RUNNER="$ROOT/usr/bin/qemu-i386 -L $ROOT/usr/i686-linux-gnu" \
RUSTDOCFLAGS="-C link-arg=--sysroot=$ROOT" \
INSTA_UPDATE=no CARGO_PROFILE_TEST_DEBUG=0 CARGO_BUILD_JOBS=2 RUST_TEST_THREADS=2 \
cargo test -p coseva -p coseva_unsafe -p coseva_macros -p coseva_macros_impl -p coseva_tests \
    --all-features --target i686-unknown-linux-gnu --no-fail-fast
```

Both commands run the macro expansion tests, integration tests, and documentation tests.
Do not exclude those tests to get a passing run.

## Macro tests

The macro implementation tests compare full expansions and diagnostics against saved snapshots.
Each expansion must parse as a Rust file before `prettyplease` formats it.
Diagnostic snapshots include the error message, source range, and rejected input.
Integration tests exercise the exported macros and renamed dependencies.
Compile-fail documentation tests cover errors that only the Rust compiler detects.

From the repository root, run the macro tests without changing snapshots:

```sh
INSTA_UPDATE=no CARGO_BUILD_JOBS=2 RUST_TEST_THREADS=2 \
cargo test -p coseva_macros_impl -p coseva_macros -p coseva_tests
```

If you change a macro expansion or diagnostic, run this command from the repository root to update its snapshot:

```sh
INSTA_UPDATE=always CARGO_BUILD_JOBS=2 RUST_TEST_THREADS=2 \
cargo test -p coseva_macros_impl
```

Before you commit, read every changed `.snap` file.
