// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Tests for service forwarding implementations.

use std::future::ready;
use std::sync::Arc;

use futures::executor::block_on;
use layered::Service;

struct EchoService;

impl Service<String> for EchoService {
    type Out = String;

    fn execute(&self, input: String) -> impl Future<Output = Self::Out> + Send {
        ready(input)
    }
}

#[test]
fn boxed_service_forwards_to_the_wrapped_service() {
    let service = Box::new(EchoService);
    let output = block_on(<Box<EchoService> as Service<String>>::execute(
        &service,
        "Hello, Boxed World!".to_string(),
    ));
    assert_eq!(output, "Hello, Boxed World!");
}

#[test]
fn arc_service_forwards_to_the_wrapped_service() {
    let service = Arc::new(EchoService);
    let output = block_on(<Arc<EchoService> as Service<String>>::execute(
        &service,
        "Hello, Arc World!".to_string(),
    ));
    assert_eq!(output, "Hello, Arc World!");
}
