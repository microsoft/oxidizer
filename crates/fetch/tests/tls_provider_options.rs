// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Complete TLS configuration must not need a process-wide crypto provider.
//! Keep provider installation in the separate `tls_process_provider` executable.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use fetch::tls::TlsOptions;
use fetch::tokio::TokioDeps;
use fetch::{HttpClient, HttpClientBuilder};
use rustls::crypto::CryptoProvider;

testing_aids::init_tracing!();

fn builder() -> HttpClientBuilder {
    assert!(CryptoProvider::get_default().is_none());
    HttpClient::builder_tokio(TokioDeps::with_clock(&tick::Clock::new_frozen(), observed::Sink::noop())).minimal_pipeline()
}

#[test]
#[cfg_attr(miri, ignore = "native tests cover platform TLS initialization")]
fn complete_explicit_configuration_needs_no_process_provider() {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let expected = Arc::clone(&provider);
    let called = Arc::new(AtomicBool::new(false));
    let observed = Arc::clone(&called);
    let options = TlsOptions::builder_rustls()
        .crypto_provider(provider)
        .server_certificate_verifier(move |selected| {
            assert!(Arc::ptr_eq(&selected, &expected));
            observed.store(true, Ordering::Relaxed);
            Arc::new(rustls_platform_verifier::Verifier::new(selected).unwrap())
        })
        .build();

    let _client = builder().tls_options(options).build();

    assert!(called.load(Ordering::Relaxed));
    assert!(CryptoProvider::get_default().is_none());
}

#[test]
#[cfg_attr(miri, ignore = "native tests cover crypto provider initialization")]
fn preconfigured_clients_need_no_process_provider() {
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(rustls::RootCertStore::empty())
        .with_no_client_auth();

    let _owned = builder().tls_options(config.clone().into()).build();
    let _shared = builder().tls_options(Arc::new(config).into()).build();

    assert!(CryptoProvider::get_default().is_none());
}

#[test]
#[cfg(feature = "native-tls")]
#[cfg_attr(miri, ignore = "native tests cover platform TLS initialization")]
fn explicit_native_configuration_needs_no_rustls_provider() {
    let _client = builder().tls_options(TlsOptions::new_native_tls()).build();

    assert!(CryptoProvider::get_default().is_none());
}

#[test]
#[cfg(not(feature = "tls"))]
#[should_panic(expected = "enable the `tls` feature")]
fn missing_neutral_defaults_explain_provider_setup() {
    let _client = builder().build();
}

#[test]
#[cfg(not(feature = "tls"))]
#[cfg_attr(miri, ignore = "native tests cover crypto provider initialization")]
#[should_panic(expected = "certificate verifier")]
fn explicit_provider_without_verifier_explains_complete_configuration() {
    let options = TlsOptions::builder_rustls()
        .crypto_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
        .build();

    let _client = builder().tls_options(options).build();
}

#[test]
#[cfg(feature = "tls")]
#[cfg_attr(miri, ignore = "native tests cover platform TLS initialization")]
fn automatic_aws_defaults_do_not_install_a_process_provider() {
    let _client = builder().build();

    assert!(CryptoProvider::get_default().is_none());
}
