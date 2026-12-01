// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![cfg_attr(coverage_nightly, feature(coverage_attribute))]
#![cfg_attr(docsrs, feature(doc_cfg))]
#![forbid(unsafe_code)]
#![warn(missing_docs)]

//! Integrates an Observed sink with the Arty runtime.
//!
//! Enrichment is the context fields attached to events. For example, a request
//! ID can follow a child task to another worker. See the
//! [basic example](https://github.com/microsoft/oxidizer/blob/main/crates/observed_arty/examples/observed_arty_basic.rs)
//! for a complete use case.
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
//! Arty enables the integration on the calling worker immediately. Each other
//! worker enables it when it processes the queued registration. Until then,
//! tasks that worker submits do not inherit enrichment through this
//! integration. Configure the runtime builder when every async task must
//! receive the integration.
//!
//! The integration captures enrichment from the thread that submits the async
//! task, even if that thread is not an Arty worker. Arty then moves the
//! captured transfer to the target worker.
//!
//! Captured enrichment comes before enrichment added inside the task. The
//! integration restores the previous worker enrichment after every poll.

mod extensions;

pub use extensions::{ObservedExt, ObservedOptions};
