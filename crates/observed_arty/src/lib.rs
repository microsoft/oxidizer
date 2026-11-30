// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![cfg_attr(coverage_nightly, feature(coverage_attribute))]
#![forbid(unsafe_code)]
#![warn(missing_docs)]

//! Integrates an Observed sink with the Arty runtime.
//!
//! Enrichment is key-value context that Observed adds to events in a scope.
//! Call [`ObservedExt::enable_observed`] with an [`observed::Sink`] before you
//! submit a task. The integration captures enrichment at submission time,
//! applies it during each async task poll, and restores the prior worker
//! context after the poll. Blocking functions submitted through
//! `spawn_blocking` are not covered.
//!
//! Enable the integration on a runtime builder:
//!
//! ```
//! use arty::runtime::Runtime;
//! use observed::Sink;
//! use observed_arty::ObservedExt as _;
//!
//! let sink = Sink::builder("example").build();
//! let runtime = Runtime::builder().enable_observed(sink).build()?;
//! runtime.stop()?;
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! You can also enable the integration on a live runtime:
//!
//! ```
//! use arty::runtime::Runtime;
//! use observed::Sink;
//! use observed_arty::ObservedExt as _;
//!
//! let runtime = Runtime::new()?;
//! let sink = Sink::builder("example").build();
//! runtime
//!     .scheduler()
//!     .block_on(async |cx| cx.control().enable_observed(sink))?;
//! runtime.stop()?;
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! Live registration runs immediately on the calling worker and is queued on
//! other workers. A worker does not capture enrichment for tasks that it
//! submits before it processes that queue. Configure the runtime builder when
//! every async task must receive the integration.
//!
//! Arty runs the task-spawn callback on the submitting worker when one exists.
//! For submissions from outside the runtime, the callback captures enrichment
//! from the submitting thread.
//!
//! Readers see transferred enrichment before enrichment added inside the task.
//! The integration restores the previous worker enrichment after every poll.

mod extensions;

pub use extensions::{ObservedExt, ObservedOptions};
