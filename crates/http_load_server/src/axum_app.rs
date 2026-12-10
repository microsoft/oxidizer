// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! The `axum` routing table over [`Workload`] (`--router axum`, the default).
//!
//! Each handler extracts what its route needs, calls the matching [`Workload`] method and converts
//! the reply body to an `axum` body. The request tally wraps only the load routes, so control
//! traffic never inflates the count the report divides by.

use std::convert::Infallible;

use axum::Router;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::HeaderMap;
use axum::middleware::{self, Next};
use axum::response::Response;
use axum::routing::{any, get, post};
use bytes::Bytes;
use futures::stream;
use performables::arc::Arc;

use crate::workload::{
    RESPONSE_CHUNK_SIZE, Reply, ReplyBody, ResponseLength, Workload, response_chunk_sizes,
};

const RESPONSE_CHUNK: Bytes = Bytes::from_static(&[0_u8; RESPONSE_CHUNK_SIZE]);

type AppState = State<Arc<Workload>>;

/// Builds the `axum` application serving every route.
pub(crate) fn build_app(workload: Arc<Workload>) -> Router {
    let load = Router::new()
        .route("/hello-world", get(hello_world))
        .route("/request-response", post(request_response))
        .route(
            "/request-response-streaming",
            post(request_response_streaming),
        )
        .route("/json", any(json))
        .route("/json-transform", post(json_transform))
        .route("/techempower/json", get(techempower_json))
        .route("/dependency", get(dependency))
        .layer(middleware::from_fn_with_state(
            Arc::clone(&workload),
            count_request,
        ));

    load.merge(
        Router::new()
            .route("/control/start", post(control_start))
            .route("/control/end", post(control_end)),
    )
    .with_state(workload)
}

async fn count_request(State(workload): AppState, request: Request, next: Next) -> Response {
    let response = next.run(request).await;
    workload.count_request();
    response
}

async fn hello_world(State(workload): AppState) -> Response {
    into_response(workload.hello_world().await)
}

async fn request_response(State(workload): AppState, body: Body) -> Response {
    into_response(
        workload
            .request_response(body, ResponseLength::Declared)
            .await,
    )
}

async fn request_response_streaming(State(workload): AppState, body: Body) -> Response {
    into_response(
        workload
            .request_response(body, ResponseLength::Unknown)
            .await,
    )
}

async fn json(State(workload): AppState, headers: HeaderMap, body: Body) -> Response {
    into_response(workload.json(&headers, body).await)
}

async fn json_transform(State(workload): AppState, body: Body) -> Response {
    into_response(workload.json_transform(body).await)
}

async fn techempower_json(State(workload): AppState) -> Response {
    into_response(workload.techempower_json())
}

async fn dependency(State(workload): AppState) -> Response {
    into_response(workload.dependency().await)
}

async fn control_start(State(workload): AppState) -> Response {
    into_response(workload.control_start())
}

async fn control_end(State(workload): AppState) -> Response {
    into_response(workload.control_end())
}

fn into_response(reply: Reply) -> Response {
    reply.map(|body| match body {
        ReplyBody::Empty => Body::empty(),
        ReplyBody::Full(bytes) => Body::from(bytes),
        ReplyBody::ZeroChunks(length) => Body::from_stream(stream::iter(
            response_chunk_sizes(length)
                .map(|size| Ok::<_, Infallible>(RESPONSE_CHUNK.slice(..size))),
        )),
    })
}
