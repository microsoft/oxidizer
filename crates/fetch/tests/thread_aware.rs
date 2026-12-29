// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Integration tests for moving a client between threads.

use std::assert_eq;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, LazyLock};

use bytes::Bytes;
use bytesbuf::mem::GlobalPool;
use fetch::HttpClient;
use fetch::fake::FakeDeps;
use fetch::tokio::TokioDeps;
use futures::future::join_all;
use observed::Sink;
use thread_aware::{ThreadAware, ThreadBuilder};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

static MEMORY: LazyLock<GlobalPool> = LazyLock::new(GlobalPool::new);

#[test]
fn client_relocation_does_not_reconfigure_pipeline() {
    let counts = Arc::new(AtomicUsize::new(0));
    let clone = Arc::clone(&counts);

    let client = HttpClient::builder_fake(
        http::StatusCode::OK,
        FakeDeps::new(
            &tick::ClockControl::new().to_clock(),
            http_extensions::HttpBodyBuilder::new_fake(),
            Sink::noop(),
        ),
    )
    .custom_pipeline(move |dispatch, _| {
        clone.fetch_add(1, Ordering::Relaxed);
        dispatch
    })
    .build();
    assert_eq!(counts.load(Ordering::Relaxed), 1);

    let builder = ThreadBuilder::default();
    let barrier = Arc::new(Barrier::new(5));
    let handles = (0..4)
        .map(|numa_node| {
            let mut client = client.clone();
            let barrier = Arc::clone(&barrier);
            let builder = builder.clone().with_numa_node(numa_node);
            std::thread::spawn(move || {
                let thread = builder.build(std::thread::current().id());
                // Align all worker starts so their relocation operations overlap.
                barrier.wait();
                client.relocate(None, &thread);
            })
        })
        .collect::<Vec<_>>();
    barrier.wait();

    for handle in handles {
        handle.join().unwrap();
    }
    // Joining every worker orders its pipeline-factory work before this relaxed read.
    assert_eq!(counts.load(Ordering::Relaxed), 1);
}

#[cfg_attr(
    miri,
    ignore = "native Tokio loopback TCP and Wiremock server calls are unavailable in Miri; native multithreaded tests cover relocation"
)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tokio_client_relocated_ensure_works() {
    let server = serve(Bytes::from("Hello World!")).await;
    let url = server.uri() + "/hello-world";
    let client = HttpClient::builder_tokio(TokioDeps::new(&tick::Clock::new_tokio(), MEMORY.clone(), Sink::noop()))
        .insecure_allow_http()
        .build();

    // Use the client on Tokio.
    let text = client.get(url.clone()).fetch_text().await.unwrap().into_body();
    assert_eq!(text, "Hello World!");

    // Move the client to worker threads.
    let builder = ThreadBuilder::default();
    let handles = (0..4)
        .map(|numa_node| {
            let mut client = client.clone();
            let url = url.clone();
            let builder = builder.clone().with_numa_node(numa_node);
            tokio::spawn(async move {
                let thread = builder.build(std::thread::current().id());
                client.relocate(None, &thread);
                let text = client.get(url).fetch_text().await.unwrap().into_body();

                assert_eq!(text, "Hello World!");
            })
        })
        .collect::<Vec<_>>();
    _ = join_all(handles).await;

    // Use the client on Tokio again.
    let text = client.get(url.clone()).fetch_text().await.unwrap().into_body();
    assert_eq!(text, "Hello World!");
}

async fn serve(body: impl Into<Bytes>) -> MockServer {
    let mock_server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/hello-world"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(body.into().to_vec()))
        .mount(&mock_server)
        .await;

    mock_server
}

testing::init_tracing!();
