// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! HTTP client implementations for load testing.
//!
//! This module contains different HTTP client implementations that can be used
//! for load testing. Each client has different characteristics and trade-offs.

use std::sync::Arc;

use arty::task::Context as ArtyContext;
use fetch::tls::TlsOptions;
use fetch::tokio::TokioDeps;
use observed::Sink;
use rustls::DigitallySignedStruct;
use rustls::SignatureScheme;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use thread_aware::ThreadAware;
use tick::Clock;

use crate::clients::oxidizer::configure_fetch_client;
use crate::clients::reqwest::ReqwestClient;
use crate::runners::RunOptions;

mod oxidizer;
mod reqwest;

#[cfg(windows)]
mod winhttp;

/// Accepts self-signed certificates used by local load-test servers.
#[derive(Debug)]
struct NoCertificateVerification {
    supported_schemes: Vec<SignatureScheme>,
}

impl NoCertificateVerification {
    fn new(provider: &Arc<CryptoProvider>) -> Self {
        Self {
            supported_schemes: provider
                .signature_verification_algorithms
                .supported_schemes(),
        }
    }
}

impl ServerCertVerifier for NoCertificateVerification {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.supported_schemes.clone()
    }
}

/// A unified HTTP client abstraction supporting multiple implementations.
#[derive(Debug, Clone, ThreadAware)]
pub(crate) enum HttpClient {
    /// Oxidizer/Fetch HTTP client.
    Oxidizer(fetch::HttpClient),
    /// Reqwest HTTP client.
    Reqwest(ReqwestClient),
}

impl HttpClient {
    /// Creates a new Oxidizer HTTP client using the Tokio runtime.
    pub(crate) fn new_fetch_tokio(clock: &Clock, options: &RunOptions) -> Self {
        let tls = TlsOptions::builder_rustls()
            .crypto_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
            .server_certificate_verifier(|provider| {
                Arc::new(NoCertificateVerification::new(&provider))
            })
            .build();
        let builder = configure_fetch_client(
            fetch::HttpClient::builder_tokio(TokioDeps::with_clock(clock, Sink::noop()))
                .tls_options(tls),
            options,
        );
        Self::Oxidizer(builder.build())
    }

    /// Creates a new Reqwest HTTP client.
    pub(crate) fn new_reqwest(clock: &Clock, options: &RunOptions) -> Self {
        Self::Reqwest(ReqwestClient::new(
            options.protocol,
            options.request_pipeline,
            options.compression,
            clock,
        ))
    }

    /// Creates a new Reqwest HTTP client using the Arty runtime's clock.
    pub(crate) fn new_reqwest_arty(builtins: &ArtyContext, options: &RunOptions) -> Self {
        Self::Reqwest(ReqwestClient::new(
            options.protocol,
            options.request_pipeline,
            options.compression,
            builtins.clock(),
        ))
    }

    /// Creates a new Fetch HTTP client using the `WinHTTP` transport.
    #[cfg(windows)]
    pub(crate) fn new_winhttp(builtins: &ArtyContext, options: &RunOptions) -> Self {
        winhttp::create_client(builtins, options)
    }
}
