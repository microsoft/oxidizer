// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![allow(
    clippy::allow_attributes,
    unreachable_pub,
    reason = "generated public items are included inside private test modules"
)]

use futures::executor::block_on;
use rest_over_grpc::handling;
use rest_over_grpc::transcoding::Transcode;
use rest_over_grpc_tests::tonic_bridge::bridge_path_fixture::{bridge_paths, other};
use tonic::{Request, Response, Status};

use self::bridge_paths::AbcServiceXRestBridge as SameNameMessage;
use self::other::Thing;
use super::unary;

mod descriptor {
    use super::{bridge_paths, other};

    include!(concat!(env!("OUT_DIR"), "/bridge_path_fixture/transcoder.rest.rs"));
}

struct Handler(&'static str);

impl bridge_paths::Self_ for Handler {
    async fn keyword_service(&self, request: Thing, _cx: &mut handling::Context) -> Result<Thing, handling::Status> {
        Ok(request)
    }
}

#[test]
fn transcoder_debug_omits_handlers_without_requiring_debug() {
    use bridge_paths::__rest_over_grpc_bridge_ABCServiceX::ABCServiceXRestBridge;

    let dispatcher = descriptor::Transcoder::new(
        ABCServiceXRestBridge::externally_authenticated(Handler("bridged-state")),
        Handler("direct-state"),
    );
    let debug = format!("{dispatcher:?}");
    assert!(!debug.contains("bridged-state"));
    assert!(!debug.contains("direct-state"));
}

#[tonic::async_trait]
impl bridge_paths::abc_service_x_server::AbcServiceX for Handler {
    async fn same_name(&self, request: Request<SameNameMessage>) -> Result<Response<SameNameMessage>, Status> {
        Ok(Response::new(request.into_inner()))
    }

    async fn cross_package(&self, request: Request<Thing>) -> Result<Response<Thing>, Status> {
        Ok(Response::new(Thing {
            value: self.0.to_owned(),
            state: request.into_inner().state,
        }))
    }
}

#[tonic::async_trait]
impl bridge_paths::self__server::Self_ for Handler {
    async fn keyword_service(&self, request: Request<Thing>) -> Result<Response<Thing>, Status> {
        Ok(Response::new(Thing {
            value: self.0.to_owned(),
            state: request.into_inner().state,
        }))
    }
}

#[expect(clippy::unwrap_used, reason = "the generated service must return valid JSON")]
fn reply(dispatcher: &impl Transcode, method: &str, path: &str) -> serde_json::Value {
    let response = unary(block_on(dispatcher.transcode(method, path, http::HeaderMap::new(), b"")));
    assert_eq!(response.status(), http::StatusCode::OK, "{path}");
    serde_json::from_slice(response.body()).unwrap()
}

#[test]
fn descriptor_dispatches_across_packages_and_escaped_traits() {
    use bridge_paths::__rest_over_grpc_bridge_ABCServiceX::ABCServiceXRestBridge;
    use bridge_paths::__rest_over_grpc_bridge_Self::SelfRestBridge;

    let dispatcher = descriptor::Transcoder::new(
        ABCServiceXRestBridge::externally_authenticated(Handler("cross")),
        SelfRestBridge::externally_authenticated(Handler("keyword")),
    );
    assert_eq!(
        reply(&dispatcher, "GET", "/v1/cross-state/ACTIVE"),
        serde_json::json!({"value": "cross", "state": "ACTIVE"})
    );
    assert_eq!(
        reply(&dispatcher, "POST", "/v1/keyword-service"),
        serde_json::json!({"value": "keyword"})
    );
}

#[test]
fn from_tonic_multi_service_with_guard_enforces_auth_on_both_services() {
    let dispatcher = descriptor::Transcoder::from_tonic((Handler("cross"), Handler("keyword"))).with_guard(super::authenticated);

    for (method, path) in [("GET", "/v1/cross-state/ACTIVE"), ("POST", "/v1/keyword-service")] {
        let rejected = unary(block_on(dispatcher.transcode(method, path, http::HeaderMap::new(), b"")));
        assert_eq!(rejected.status(), http::StatusCode::UNAUTHORIZED, "{path}");
    }

    let mut authed = http::HeaderMap::new();
    authed.insert(http::header::AUTHORIZATION, http::HeaderValue::from_static("Bearer trusted"));

    let first = unary(block_on(dispatcher.transcode("GET", "/v1/cross-state/ACTIVE", authed.clone(), b"")));
    assert_eq!(first.status(), http::StatusCode::OK);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(first.body()).unwrap(),
        serde_json::json!({"value": "cross", "state": "ACTIVE"})
    );

    let second = unary(block_on(dispatcher.transcode("POST", "/v1/keyword-service", authed, b"")));
    assert_eq!(second.status(), http::StatusCode::OK);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(second.body()).unwrap(),
        serde_json::json!({"value": "keyword"})
    );
}
