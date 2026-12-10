// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use performables::arc::Arc;
use std::path::PathBuf;

use rustls_pki_types::pem::PemObject;
use rustls_pki_types::{CertificateDer, PrivateKeyDer};

use crate::Args;

pub(super) fn load_tls_config(args: &Args) -> Result<Option<rustls::ServerConfig>, ohno::AppError> {
    // Validate TLS arguments
    match (&args.cert, &args.key) {
        (Some(cert_path), Some(key_path)) => Ok(Some(load_tls_config_core(cert_path, key_path)?)),
        (None, None) => Ok(None),
        _ => {
            ohno::bail!("Both --cert and --key must be provided together to enable HTTPS");
        }
    }
}

fn load_tls_config_core(
    cert_path: &PathBuf,
    key_path: &PathBuf,
) -> Result<rustls::ServerConfig, ohno::AppError> {
    let cert_chain = CertificateDer::pem_file_iter(cert_path)?.collect::<Result<Vec<_>, _>>()?;

    let private_key = PrivateKeyDer::from_pem_file(key_path)?;

    let mut config = rustls::ServerConfig::builder_with_provider(Arc::into_std_arc(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    )))
    .with_safe_default_protocol_versions()?
    .with_no_client_auth()
    .with_single_cert(cert_chain, private_key)?;

    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];

    Ok(config)
}
