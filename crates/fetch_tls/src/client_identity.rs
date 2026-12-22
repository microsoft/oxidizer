// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! A client identity for mutual TLS (`mTLS`).
//!
//! [`ClientIdentity`] contains a `DER`-encoded certificate chain and private
//! key. Backends that support client identities convert it to their own format.

use std::fmt;

use rustls_pki_types::pem::PemObject;

/// An error from constructing [`ClientIdentity`] from key material.
#[ohno::error]
pub struct ClientIdentityError;

/// Client identity for mutual TLS (`mTLS`) authentication.
///
/// Contains the certificate chain and private key for the TLS handshake.
/// Backends that support client identities convert the `DER` bytes to their
/// required format. Use `TlsOptions::builder_rustls()` on any platform, or
/// `TlsOptions::builder_native_tls()` on non-Windows platforms other than
/// non-`macOS` Apple targets (such as Linux and `macOS`).
///
/// # Example
///
/// ```rust,no_run
/// use fetch_tls::ClientIdentity;
///
/// # fn example() -> Result<(), Box<dyn std::error::Error>> {
/// let cert_pem = std::fs::read("client.pem")?;
/// let key_pem = std::fs::read("client-key.pem")?;
/// let identity = ClientIdentity::from_pem(&cert_pem, &key_pem)?;
/// # let _ = identity;
/// # Ok(())
/// # }
/// ```
pub struct ClientIdentity {
    cert_chain: Vec<rustls_pki_types::CertificateDer<'static>>,
    private_key: rustls_pki_types::PrivateKeyDer<'static>,
}

impl Clone for ClientIdentity {
    fn clone(&self) -> Self {
        Self {
            cert_chain: self.cert_chain.clone(),
            // `PrivateKeyDer` does not implement `Clone` because it contains
            // sensitive key material. `clone_key` makes this copy explicit.
            private_key: self.private_key.clone_key(),
        }
    }
}

impl ClientIdentity {
    /// Creates a client identity from `PEM`-encoded certificate and private key.
    ///
    /// `cert_pem` can contain zero or more certificates. Put the leaf first,
    /// followed by intermediate certificates. A backend can reject an empty
    /// chain when it builds. The method uses the first supported key in
    /// `key_pem` (`PKCS#1`, `PKCS#8`, or `SEC1`) and ignores later content.
    /// The backend validates the decoded certificate and key data.
    ///
    /// Native TLS accepts only `PKCS#8` keys and does not support client
    /// identities on Windows or on Apple platforms other than `macOS`. Rustls
    /// key support depends on the crypto provider. The built-in `aws-lc-rs`
    /// and `ring` providers also accept `PKCS#1` and `SEC1` keys.
    ///
    /// # Errors
    ///
    /// Returns an error for malformed `PEM` found while it searches for
    /// certificates or the first supported private key. It also returns an
    /// error when no supported key exists. Input without a certificate block
    /// creates an empty certificate chain.
    pub fn from_pem(cert_pem: &[u8], key_pem: &[u8]) -> Result<Self, ClientIdentityError> {
        let cert_chain: Vec<rustls_pki_types::CertificateDer<'static>> = rustls_pki_types::CertificateDer::pem_slice_iter(cert_pem)
            .collect::<Result<_, _>>()
            .map_err(ClientIdentityError::caused_by)?;
        let private_key = rustls_pki_types::PrivateKeyDer::from_pem_slice(key_pem).map_err(ClientIdentityError::caused_by)?;
        Ok(Self { cert_chain, private_key })
    }

    /// Creates a client identity from `DER`-encoded certificate and private key.
    ///
    /// `cert_chain` must put the leaf first. `key_der` must contain a
    /// `PKCS#8`-encoded private key. The iterator items and key must provide
    /// their bytes through `AsRef<[u8]>`.
    #[must_use]
    pub fn from_der<I, C, K>(cert_chain: I, key_der: K) -> Self
    where
        I: IntoIterator<Item = C>,
        C: AsRef<[u8]>,
        K: AsRef<[u8]>,
    {
        let cert_chain = cert_chain
            .into_iter()
            .map(|c| rustls_pki_types::CertificateDer::from(c.as_ref().to_vec()))
            .collect();
        let private_key = rustls_pki_types::PrivateKeyDer::from(rustls_pki_types::PrivatePkcs8KeyDer::from(key_der.as_ref().to_vec()));
        Self { cert_chain, private_key }
    }

    /// Returns the certificate chain as rustls types.
    #[cfg(any(feature = "rustls", test))]
    pub(crate) fn cert_chain(&self) -> &[rustls_pki_types::CertificateDer<'static>] {
        &self.cert_chain
    }

    /// Returns the private key as rustls types.
    #[cfg(any(feature = "rustls", test))]
    pub(crate) fn private_key(&self) -> &rustls_pki_types::PrivateKeyDer<'static> {
        &self.private_key
    }
}

#[cfg(all(
    any(feature = "native-tls", test),
    not(windows),
    any(not(target_vendor = "apple"), target_os = "macos")
))]
impl ClientIdentity {
    /// Builds a [`native_tls::Identity`] from this client identity.
    ///
    /// Converts the `DER` values to `PEM` for
    /// [`native_tls::Identity::from_pkcs8`]. Returns an error if the key is not
    /// `PKCS#8` or the platform rejects the identity.
    pub(crate) fn build_native_identity(&self) -> Result<native_tls::Identity, ClientIdentityError> {
        self.build_native_identity_with(|certificates, key| {
            native_tls::Identity::from_pkcs8(certificates, key).map_err(ClientIdentityError::caused_by)
        })
    }

    fn build_native_identity_with<T>(
        &self,
        build: impl FnOnce(&[u8], &[u8]) -> Result<T, ClientIdentityError>,
    ) -> Result<T, ClientIdentityError> {
        let key_pkcs8_der = match &self.private_key {
            rustls_pki_types::PrivateKeyDer::Pkcs8(key) => key.secret_pkcs8_der(),
            _ => {
                return Err(ClientIdentityError::caused_by("native-tls backend requires a `PKCS#8` private key"));
            }
        };

        let mut cert_pem = Vec::new();
        for cert in &self.cert_chain {
            write_pem_block(&mut cert_pem, "CERTIFICATE", cert.as_ref());
        }
        let mut key_pem = Vec::new();
        write_pem_block(&mut key_pem, "PRIVATE KEY", key_pkcs8_der);

        build(&cert_pem, &key_pem)
    }
}

/// Writes a `PEM`-encoded object to `out`.
///
/// Uses the `RFC 7468` format with 64-character `base64` lines.
#[cfg(any(
    test,
    all(feature = "native-tls", not(windows), any(not(target_vendor = "apple"), target_os = "macos"))
))]
fn write_pem_block(out: &mut Vec<u8>, label: &str, der: &[u8]) {
    use std::io::Write;

    use base64::Engine as _;

    let body = base64::engine::general_purpose::STANDARD.encode(der);
    writeln!(out, "-----BEGIN {label}-----").expect("writing to Vec cannot fail");
    for line in body.as_bytes().chunks(64) {
        out.extend_from_slice(line);
        out.push(b'\n');
    }
    writeln!(out, "-----END {label}-----").expect("writing to Vec cannot fail");
}

impl fmt::Debug for ClientIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClientIdentity")
            .field("cert_chain_len", &self.cert_chain.len())
            .field("private_key", &"<redacted>")
            .finish()
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn pem_lines_are_exactly_sixty_four_columns() {
        let mut out = Vec::new();
        write_pem_block(&mut out, "CERTIFICATE", &[0; 49]);
        assert_eq!(
            String::from_utf8(out).unwrap(),
            format!("-----BEGIN CERTIFICATE-----\n{}\nAA==\n-----END CERTIFICATE-----\n", "A".repeat(64))
        );
    }

    #[test]
    fn from_pem_parses_valid_cert_and_key() {
        // The parser identifies each item by its label and treats the body as
        // opaque DER. Short placeholder values can test the successful path.
        let mut cert_pem = Vec::new();
        write_pem_block(&mut cert_pem, "CERTIFICATE", &[0x30, 0x00]);
        write_pem_block(&mut cert_pem, "CERTIFICATE", &[0x30, 0x01, 0x00]);

        let mut key_pem = Vec::new();
        write_pem_block(&mut key_pem, "PRIVATE KEY", &[0x30, 0x00]);

        let identity = ClientIdentity::from_pem(&cert_pem, &key_pem).expect("valid PEM parses");
        assert_eq!(identity.cert_chain().len(), 2);
        assert!(matches!(identity.private_key(), rustls_pki_types::PrivateKeyDer::Pkcs8(_)));
    }

    #[test]
    fn from_pem_fails_for_invalid_pem() {
        ClientIdentity::from_pem(b"not a pem", b"not a key").unwrap_err();
    }

    #[test]
    fn from_der_constructs_identity() {
        let identity = ClientIdentity::from_der(vec![vec![0x30u8, 0x00]], vec![0x30u8, 0x00]);
        assert_eq!(identity.cert_chain.len(), 1);
    }

    #[test]
    fn clone_preserves_cert_chain_length() {
        let identity = ClientIdentity::from_der(vec![vec![0x30u8, 0x00], vec![0x30u8, 0x00]], vec![0x30u8, 0x00]);
        let cloned = identity.clone();
        assert_eq!(identity.cert_chain.len(), 2);
        assert_eq!(cloned.cert_chain.len(), 2);
    }

    #[test]
    fn debug_redacts_private_key() {
        let identity = ClientIdentity::from_der(vec![vec![0x30u8, 0x00]], vec![0x30u8, 0x00]);
        let debug_output = format!("{identity:?}");
        assert!(debug_output.contains("<redacted>"));
        assert!(debug_output.contains("cert_chain_len: 1"));
    }

    #[test]
    fn write_pem_block_round_trips() {
        let mut out = Vec::new();
        write_pem_block(&mut out, "PRIVATE KEY", b"hello");
        let text = std::str::from_utf8(&out).unwrap();
        assert!(text.starts_with("-----BEGIN PRIVATE KEY-----\n"));
        assert!(text.contains("aGVsbG8=")); // base64("hello")
        assert!(text.trim_end().ends_with("-----END PRIVATE KEY-----"));
    }

    #[cfg(all(not(windows), any(not(target_vendor = "apple"), target_os = "macos")))]
    mod native_identity {
        use rustls_pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs1KeyDer, PrivateSec1KeyDer};

        use super::super::{ClientIdentity, ClientIdentityError};

        #[test]
        fn native_identity_serializes_each_certificate_and_key_with_exact_labels() {
            let identity = ClientIdentity::from_der([[1, 2, 3], [4, 5, 6]], [7, 8, 9]);
            let result = identity
                .build_native_identity_with(|certificates, key| {
                    assert_eq!(
                        certificates,
                        b"-----BEGIN CERTIFICATE-----\nAQID\n-----END CERTIFICATE-----\n\
                          -----BEGIN CERTIFICATE-----\nBAUG\n-----END CERTIFICATE-----\n"
                    );
                    assert_eq!(key, b"-----BEGIN PRIVATE KEY-----\nBwgJ\n-----END PRIVATE KEY-----\n");
                    Ok(73)
                })
                .unwrap();
            assert_eq!(result, 73);
            let error = identity
                .build_native_identity_with::<()>(|_, _| Err(ClientIdentityError::caused_by("identity rejected")))
                .unwrap_err();
            assert!(error.to_string().contains("identity rejected"));
        }

        #[test]
        #[cfg_attr(miri, ignore = "native-tls uses platform TLS FFI")]
        fn build_native_identity_fails_for_invalid_certificate() {
            let identity = ClientIdentity::from_der(vec![vec![0xffu8, 0xff]], vec![0x30u8, 0x00]);

            let Err(err) = identity.build_native_identity() else {
                panic!("expected error for invalid certificate");
            };
            // The match must accept the PKCS#8 key. `native_tls` must reject the
            // invalid certificate instead of our key-format guard.
            let msg = format!("{err}");
            assert!(
                !msg.contains("requires a `PKCS#8` private key"),
                "PKCS#8 key was incorrectly rejected: {msg}"
            );
        }

        #[test]
        fn build_native_identity_rejects_pkcs1_key() {
            // Construct this value directly to use the `PKCS#1` variant.
            let identity = ClientIdentity {
                cert_chain: vec![CertificateDer::from(vec![0x30, 0x00])],
                private_key: PrivateKeyDer::Pkcs1(PrivatePkcs1KeyDer::from(vec![0x30, 0x00])),
            };

            let Err(err) = identity.build_native_identity() else {
                panic!("expected error for PKCS#1 key");
            };
            assert!(format!("{err}").contains("`PKCS#8` private key"));
        }

        #[test]
        fn build_native_identity_rejects_sec1_key() {
            let identity = ClientIdentity {
                cert_chain: vec![CertificateDer::from(vec![0x30, 0x00])],
                private_key: PrivateKeyDer::Sec1(PrivateSec1KeyDer::from(vec![0x30, 0x00])),
            };

            let Err(err) = identity.build_native_identity() else {
                panic!("expected error for SEC1 key");
            };
            assert!(format!("{err}").contains("`PKCS#8` private key"));
        }
    }
}
