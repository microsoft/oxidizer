// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Native TLS behavior for the Arty runtime integration.

testing_aids::init_tracing!();

use arty::task::Context;
use bytesbuf::mem::GlobalPool;
use fetch::HttpClient;
use fetch::arty::ArtyDeps;
use observed::Sink;

#[cfg_attr(miri, ignore = "native tests cover platform TLS initialization and Mio I/O setup")]
#[arty::test]
async fn native_tls_feature_builds_arty_client(context: Context) {
    let deps = ArtyDeps::from_context(&context, GlobalPool::new(), Sink::noop());
    let _client = HttpClient::new_arty(deps);
}
