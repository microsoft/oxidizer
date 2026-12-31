// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::pin::Pin;
use std::task::{Context, Poll};

use crate::clients::HttpClient;
use crate::common::ExampleContext;
use crate::examples::Example;
use crate::url::Url;

#[derive(Debug, Clone, Default)]
#[non_exhaustive]
pub(crate) struct Alloc;

impl Example for Alloc {
    type Config = ();

    fn config(&self) -> Self::Config {}

    fn path(&self) -> &'static str {
        "/alloc"
    }

    async fn run(
        _client: HttpClient,
        _config: Self::Config,
        _url: Url,
        _context: ExampleContext,
    ) -> Result<(), ohno::AppError> {
        for _ in 0..100 {
            let data = allocate_bytes(50 * 1024); // Allocate 50 KB
            Yield::default().await;
            drop(data);
        }

        Ok(())
    }
}

fn allocate_bytes(size: usize) -> Vec<u8> {
    let buffer = vec![0; size];
    buffer
}

#[derive(Debug, Default)]
struct Yield {
    yielded: bool,
}

impl Future for Yield {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        if self.yielded {
            Poll::Ready(())
        } else {
            self.yielded = true;
            cx.waker().wake_by_ref();
            Poll::Pending
        }
    }
}
