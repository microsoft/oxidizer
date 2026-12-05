// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! The client side, which produces telemetry about outgoing HTTP requests.

mod events;
mod full_url;
mod layer;
mod request;
mod response_body;
mod service;

pub use layer::Client;
