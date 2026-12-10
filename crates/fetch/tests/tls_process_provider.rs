// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! A separate executable isolates the process-wide provider from no-provider tests.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use fetch::HttpClient;
use fetch::tls::TlsOptions;
use fetch::tokio::TokioDeps;
use rustls::crypto::CryptoProvider;

testing_aids::init_tracing!();

#[test]
#[cfg_attr(miri, ignore = "native tests cover platform TLS initialization")]
fn installed_provider_precedes_fallback_but_explicit_provider_still_wins() {
    assert!(CryptoProvider::get_default().is_none());
    rustls::crypto::aws_lc_rs::default_provider().install_default().unwrap();
    let installed = CryptoProvider::get_default().unwrap();

    for explicit in [None, Some(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))] {
        let expected = Arc::clone(explicit.as_ref().unwrap_or(installed));
        let called = Arc::new(AtomicBool::new(false));
        let observed = Arc::clone(&called);
        let mut options = TlsOptions::builder_rustls().server_certificate_verifier(move |selected| {
            assert!(Arc::ptr_eq(&selected, &expected));
            observed.store(true, Ordering::Relaxed);
            Arc::new(rustls_platform_verifier::Verifier::new(selected).unwrap())
        });
        if let Some(provider) = explicit {
            options = options.crypto_provider(provider);
        }

        let _client = HttpClient::builder_tokio(TokioDeps::with_clock(&tick::Clock::new_frozen(), observed::Sink::noop()))
            .tls_options(options.build())
            .minimal_pipeline()
            .build();

        assert!(called.load(Ordering::Relaxed));
    }
}
