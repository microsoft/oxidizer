// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Compare Enactor, Actix, Kameo, and xtra on one worker thread per runtime.
//!
//! Run `cargo bench -p enactor_benches --bench enactor_frameworks`.
//!
//! `request_reply` measures the time to increment a counter and receive the new total.
//! `batch` measures how many increments the actor handles per second. The sender
//! requests the total on the last of 64 increments and waits before the next batch.
//! Each mailbox holds 64 messages.
//!
//! The measurements include scheduling but exclude startup, the first request, and shutdown.
//! Enactor uses Arty. Kameo uses Tokio. Actix uses local tasks on Tokio.
//!
//! To measure the effect of scheduling, compare the same workload across runtimes.
//! The `plain_*` cases use Enactor's message type, bounded channel, and reply channel without the actor loop.
//! The `xtra_*` cases run the same xtra actor on each runtime.
//! For one-way messages, xtra queues the message and the sender discards the reply handle.
//!
//! Compare `enactor` with `plain_arty` to estimate the cost of Enactor's actor loop and request API.
//! Compare `enactor` with `enactor_with_timer` to measure the cost of keeping one timer active.
//! The timer starts before measurement and does not expire during the sample.
//! Actix and Kameo use different channels, so their differences from the plain task also include channel costs.
