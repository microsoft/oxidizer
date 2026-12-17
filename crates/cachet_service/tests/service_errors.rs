// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Typed adapter and extension failures through scripted in-memory services.

use std::future::ready;
use std::pin::pin;
use std::task::{Context, Poll, Waker};

use cachet_service::{CacheOperation, CacheResponse, CacheServiceExt, ServiceAdapter};
use cachet_tier::{CacheEntry, CacheTier, Error};
use layered::Service;

struct Scripted(bool);

#[cfg(test)]
impl Service<CacheOperation<String, i32>> for Scripted {
    type Out = Result<CacheResponse<i32>, Error>;

    fn execute(&self, input: CacheOperation<String, i32>) -> impl Future<Output = Self::Out> + Send {
        ready(if self.0 {
            Err(Error::from_message("scripted failure"))
        } else {
            Ok(match input {
                CacheOperation::Clear => CacheResponse::Get(None),
                _ => CacheResponse::Clear,
            })
        })
    }
}

#[cfg(test)]
fn completed<T>(future: impl Future<Output = T>) -> T {
    let mut future = pin!(future);
    let Poll::Ready(value) = future.as_mut().poll(&mut Context::from_waker(Waker::noop())) else {
        panic!("the scripted service is immediately ready");
    };
    value
}

#[test]
fn adapter_propagates_service_errors() {
    let key = String::from("key");
    let adapter = ServiceAdapter::new(Scripted(true));
    let errors = [
        completed(adapter.get(&key)).unwrap_err(),
        completed(adapter.insert(key.clone(), CacheEntry::new(1))).unwrap_err(),
        completed(adapter.invalidate(&key)).unwrap_err(),
        completed(adapter.clear()).unwrap_err(),
    ];
    for error in errors {
        assert_eq!(error.to_string(), "scripted failure");
    }
}

#[test]
fn adapter_rejects_wrong_responses() {
    let key = String::from("key");
    let adapter = ServiceAdapter::new(Scripted(false));
    let _ = completed(adapter.get(&key)).unwrap_err();
    let _ = completed(adapter.insert(key.clone(), CacheEntry::new(1))).unwrap_err();
    let _ = completed(adapter.invalidate(&key)).unwrap_err();
    let _ = completed(adapter.clear()).unwrap_err();
}

#[test]
fn extensions_propagate_service_errors() {
    let key = String::from("key");
    let service = Scripted(true);
    let errors = [
        completed(CacheServiceExt::get(&service, &key)).unwrap_err(),
        completed(CacheServiceExt::insert(&service, key.clone(), CacheEntry::new(1))).unwrap_err(),
        completed(CacheServiceExt::invalidate(&service, &key)).unwrap_err(),
        completed(CacheServiceExt::clear(&service)).unwrap_err(),
    ];
    for error in errors {
        assert_eq!(error.to_string(), "scripted failure");
    }
}

#[test]
fn extensions_reject_wrong_responses() {
    let key = String::from("key");
    let service = Scripted(false);
    let _ = completed(CacheServiceExt::get(&service, &key)).unwrap_err();
    let _ = completed(CacheServiceExt::insert(&service, key.clone(), CacheEntry::new(1))).unwrap_err();
    let _ = completed(CacheServiceExt::invalidate(&service, &key)).unwrap_err();
    let _ = completed(CacheServiceExt::clear(&service)).unwrap_err();
}
