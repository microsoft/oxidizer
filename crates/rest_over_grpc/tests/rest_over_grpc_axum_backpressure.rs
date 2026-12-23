// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Demand and cancellation at the HTTP body boundary.

mod support;

#[test]
fn axum_delivers_one_frame_and_cancels_on_drop() {
    use axum_core::response::IntoResponse as _;

    support::check_first_frame(|response| response.into_response().into_body());
}
