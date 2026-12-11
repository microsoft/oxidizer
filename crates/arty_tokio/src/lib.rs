// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![cfg_attr(coverage_nightly, feature(coverage_attribute))]
#![forbid(unsafe_code)]
#![warn(missing_docs)]

//! Lets [`arty`] tasks use Tokio-based libraries.
//!
//! [`TokioCompatExt`] runs each Arty worker inside the context of a Tokio runtime. Arty tasks can
//! then spawn Tokio tasks and use libraries that need a Tokio runtime context:
//!
//! ```
//! # use arty::task::Context;
//! # use arty_tokio::TokioCompatExt as _;
//! # #[arty::main]
//! # async fn main(cx: Context) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
//! cx.control().tokio_compat().await;
//! // Every worker that was live during the call now runs tasks inside Tokio.
//! let value = tokio::spawn(async { 42 }).await?;
//! assert_eq!(value, 42);
//! # Ok(())
//! # }
//! ```
//!
//! Tokio timers need the Tokio `time` feature and an enabled time driver. Networking and I/O need
//! the matching Tokio features and an enabled I/O driver. Enable these drivers when you build a
//! Tokio runtime yourself.
//!
//! Tokio tasks run on Tokio workers. They do not receive [`arty::task::Context`] or keep Arty
//! thread-aware state. Do not call `tokio::task::block_in_place`, `Runtime::block_on`, or
//! `Handle::block_on` from an Arty worker. `LocalSet` and `spawn_local` are not integrated with
//! Arty.

use tokio::runtime::{Handle, Runtime};

mod extensions;

pub use extensions::{TokioCompat, TokioCompatExt};

/// Selects the Tokio runtime that Arty workers enter.
///
/// Convert a borrowed or owned [`Handle`] of a runtime that the application owns. To let Arty keep
/// a runtime alive, convert the [`Runtime`] itself. Create the runtime yourself to handle creation
/// failure or to configure its drivers. The value is opaque, and its [`Debug`] output does not
/// show runtime details.
#[derive(derive_more::Debug)]
pub struct TokioHandle {
    #[debug(ignore)]
    handle: Handle,
    #[debug(ignore)]
    owned_runtime: Option<Runtime>,
}

impl From<Runtime> for TokioHandle {
    fn from(runtime: Runtime) -> Self {
        Self {
            handle: runtime.handle().clone(),
            owned_runtime: Some(runtime),
        }
    }
}

impl From<Handle> for TokioHandle {
    fn from(handle: Handle) -> Self {
        Self {
            handle,
            owned_runtime: None,
        }
    }
}

impl From<&Handle> for TokioHandle {
    fn from(handle: &Handle) -> Self {
        handle.clone().into()
    }
}
