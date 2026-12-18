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

use self::bridge_paths::AbcServiceXRestBridge;
use self::other::{State, Thing};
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
        ABCServiceXRestBridge::externally_authenticated(Handler("bridged")),
        Handler("direct"),
    );
    assert_eq!(format!("{dispatcher:?}"), "Transcoder { .. }");
}

#[tonic::async_trait]
impl bridge_paths::abc_service_x_server::AbcServiceX for Handler {
    async fn same_name(&self, request: Request<AbcServiceXRestBridge>) -> Result<Response<AbcServiceXRestBridge>, Status> {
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

// The five manual services share the same tonic RPC. Only the package defines
// `Input`, and only the dispatcher's parent imports `State`.
macro_rules! package {
    ($module:ident, $server:ident, $service:ident, $bridge_module:ident, $bridge:ident) => {
        #[allow(
            non_camel_case_types,
            dead_code,
            clippy::renamed_function_params,
            clippy::needless_pass_by_value,
            clippy::unnecessary_wraps,
            reason = "generated fixture includes Library_0 and unused bridge constructors"
        )]
        mod $module {
            pub(super) use super::Thing as Input;
            mod $server {
                pub(super) use super::super::bridge_paths::self__server::Self_ as $service;
            }
            include!(concat!(env!("OUT_DIR"), "/manual_bridge/", stringify!($module), ".rest.rs"));
            pub(super) use $bridge_module::$bridge as Bridge;
        }
    };
}

package!(a, library_server, Library, __rest_over_grpc_bridge_Library, LibraryRestBridge);
package!(b, library_server, Library, __rest_over_grpc_bridge_Library, LibraryRestBridge);
package!(c, library0_server, Library0, __rest_over_grpc_bridge_Library_0, Library_0RestBridge);
package!(t, t_server, T, __rest_over_grpc_bridge_T, TRestBridge);
package!(g, g_server, G, __rest_over_grpc_bridge_G, GRestBridge);

mod manual {
    use super::{a, b, c, g, t};

    include!(concat!(env!("OUT_DIR"), "/manual_bridge/transcoder.rest.rs"));
}

#[test]
fn manual_dispatch_preserves_relative_paths_and_distinct_handler_names() {
    let dispatcher = manual::Transcoder::new(
        a::Bridge::externally_authenticated(Handler("first")),
        b::Bridge::externally_authenticated(Handler("second")),
        c::Bridge::externally_authenticated(Handler("natural")),
        t::Bridge::externally_authenticated(Handler("type")),
        g::Bridge::externally_authenticated(Handler("guard")),
    );
    for (path, handler) in [
        ("/a/ACTIVE", "first"),
        ("/b/ACTIVE", "second"),
        ("/c/ACTIVE", "natural"),
        ("/t/ACTIVE", "type"),
        ("/g/ACTIVE", "guard"),
    ] {
        assert_eq!(
            reply(&dispatcher, "GET", path),
            serde_json::json!({"value": handler, "state": "ACTIVE"})
        );
    }
}
