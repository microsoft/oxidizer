// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! These benchmarks time counter updates in Enactor, Actix, Kameo, and xtra.
//! Timings include scheduling and channel costs. Use them to compare each
//! framework and runtime together, not to rank the frameworks in isolation.
//!
//! # What we measure
//!
//! One sender and one counter share a worker thread. Each mailbox holds 64 messages.
//! In `request_reply`, the sender waits for the new total after each increment.
//! In `batch`, it sends 63 increments without waiting, then asks for the total
//! on the 64th. Criterion reports time per batch and increments per second.
//!
//! The sender checks each total before the next iteration. We time this check
//! but exclude startup, an initial request that adds zero, and shutdown.
//! In `enactor_with_timer`, one timer stays pending throughout the sample.
//!
//! # How to compare revisions
//!
//! ```sh
//! cargo bench -p enactor_benches --bench enactor_frameworks -- --sample-size 30 --warm-up-time 1 --measurement-time 2
//! ```
//!
//! Use the same benchmark code, machine, and toolchain for both revisions.
//! Alternate between revisions until you have three runs of each.
//! Append `--save-baseline old1` to the command and change the name for each run.
//! For each case, read `median.point_estimate` from each run's `estimates.json`
//! under `target/criterion`. Report the median of the three values per revision
//! and note any large differences between runs.
//!
//! # How to compare frameworks
//!
//! Enactor runs on Arty, Kameo on Tokio, and Actix on local Tokio tasks.
//! `plain_arty` uses Enactor's channels without the actor loop. To see how the
//! runtime affects the same code, compare the `plain_*` cases or the `xtra_*` cases.
//!
//! In xtra, the sender gives the first 63 increments higher priority so the
//! final request cannot overtake them. The batch time includes that work and
//! the cost of discarding the 63 reply handles.
//!
//! These single-worker results do not predict application throughput with
//! multiple senders or messages between threads.
