// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![cfg_attr(coverage_nightly, feature(coverage_attribute))]
#![cfg_attr(docsrs, feature(doc_cfg))]
#![forbid(unsafe_code)]
#![warn(missing_docs)]

//! Integrates an Observed sink with the Arty runtime.
//!
//! Enrichment is context attached to events, such as a request ID.
//! This integration transfers that context when an Arty task moves to another
//! worker. See the [basic example] for a complete request-context example.
//!
//! Call [`ObservedExt::enable_observed`] with an [`observed::Sink`] before you
//! submit a task. The integration transfers enrichment into Arty async tasks.
//! It captures the enrichment at submission time, restores it for each task
//! poll, and removes it after the poll. Blocking functions submitted through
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
//! Live registration runs immediately on the calling worker. Each other worker
//! enables it when that worker processes the queued registration. Until then,
//! tasks that worker submits do not inherit enrichment through this
//! integration. Configure the runtime builder when every async task must
//! receive the integration.
//!
//! Arty runs the task-spawn callback on the submitting worker when one exists.
//! The integration therefore captures enrichment from the thread that submits
//! the async task, even if that thread is not an Arty worker.
//!
//! Captured enrichment appears before enrichment added inside the task.
//! The integration restores the previous worker enrichment after every poll.
//!
//! [basic example]: https://github.com/microsoft/oxidizer/tree/main/crates/observed_arty/examples/observed_arty_basic.rs

mod extensions;

pub use extensions::{ObservedExt, ObservedOptions};
