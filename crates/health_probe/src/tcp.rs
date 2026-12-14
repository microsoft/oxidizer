// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! TCP readiness over a [`health::Monitor`].
//!
//! The adapter owns a dedicated readiness listener. Applications own the address,
//! runtime, task lifecycle, and probe configuration.

#[cfg(any(test, feature = "tcp-readiness-tokio"))]
#[cfg_attr(docsrs, doc(cfg(feature = "tcp-readiness-tokio")))]
pub mod readiness_tokio;
