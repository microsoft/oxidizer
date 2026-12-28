// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Command-line entry point for the Seismograph tools.

// Linux ARM64 hosts can use 16-KiB or 64-KiB kernel pages where snmalloc
// reservations return null, so default to the system allocator there while
// keeping dynamic selection everywhere.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
rallocator::rallocator!(backend = dynamic, default = system);
#[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
rallocator::rallocator!(backend = dynamic, default = snmalloc);

fn main() -> std::process::ExitCode {
    seismograph_cli::execute(std::env::args_os().collect())
}
