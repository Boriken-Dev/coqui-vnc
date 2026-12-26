//! Whether a server's certificate can be trusted.
//!
//! A certificate that does not hold is not refused inside the handshake: the handshake ends, and before anything else is
//! sent the program is asked. The server has proved by then that it holds the certificate's key.

use alloc::sync::Arc;
use std::sync::{Mutex, PoisonError};

use rustls::client::WebPkiServerVerifier;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{
    CertificateError, ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme,
};

use crate::Error;

/// Who vouches for a server's certificate.
#[derive(Clone, Default)]
#[non_exhaustive]
pub enum Trust {
    /// The public authorities, as browsers know them.
    #[default]
    Public,
    /// These authorities, or certificates that are trusted themselves, in PEM.
    Authorities(Vec<u8>),
}

impl core::fmt::Debug for Trust {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Public => f.write_str("Public"),
            Self::Authorities(pem) => write!(f, "Authorities({} bytes)", pem.len()),
        }
    }
}

impl Trust {
    fn roots(&self) -> Result<RootCertStore, Error> {
        let mut roots = RootCertStore::empty();
        match self {
            Self::Public => roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned()),
            Self::Authorities(pem) => {
                for certificate in rustls_pemfile::certs(&mut pem.as_slice()) {
                    certificate
                        .ok()
                        .and_then(|certificate| roots.add(certificate).ok())
                        .ok_or_else(|| Error::Tls("an authority that cannot be read".into()))?;
                }
                if roots.is_empty() {
                    return Err(Error::Tls("no authorities among the given ones".into()));
                }
            }
        }
        Ok(roots)
    }
}

/// What was found wrong with a server's certificate, once it has shown one.
#[derive(Debug, Clone, Default)]
pub(crate) struct Verdict(Arc<Mutex<Option<String>>>);

impl Verdict {
    pub(crate) fn problem(&self) -> Option<String> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn set(&self, problem: Option<String>) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = problem;
    }
}

pub(crate) fn config(trust: &Trust) -> Result<(ClientConfig, Verdict), Error> {
    let provider = provider();
    let roots = Arc::new(trust.roots()?);
    let inner = WebPkiServerVerifier::builder_with_provider(roots, provider.clone())
        .build()
        .map_err(|error| Error::Tls(error.to_string()))?;
    let verdict = Verdict::default();
    let verifier = Arc::new(Noting {
        inner,
        verdict: verdict.clone(),
    });
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|error| Error::Tls(error.to_string()))?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    Ok((config, verdict))
}

/// Lets every certificate through, and notes what is wrong with it.
#[derive(Debug)]
struct Noting {
    inner: Arc<WebPkiServerVerifier>,
    verdict: Verdict,
}

impl ServerCertVerifier for Noting {
    fn verify_server_cert(
        &self,
        certificate: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        name: &ServerName<'_>,
        ocsp: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let verified = self
            .inner
            .verify_server_cert(certificate, intermediates, name, ocsp, now);
        self.verdict
            .set(verified.err().map(|error| problem(&error)));
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner
            .verify_tls12_signature(message, certificate, signature)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner
            .verify_tls13_signature(message, certificate, signature)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}

/// What is wrong, as a person would say it.
fn problem(error: &rustls::Error) -> String {
    let rustls::Error::InvalidCertificate(error) = error else {
        return error.to_string();
    };
    match error {
        CertificateError::UnknownIssuer => "no known authority vouches for it".into(),
        CertificateError::Expired | CertificateError::ExpiredContext { .. } => {
            "it has expired".into()
        }
        CertificateError::NotValidYet | CertificateError::NotValidYetContext { .. } => {
            "it is not valid yet".into()
        }
        CertificateError::NotValidForName | CertificateError::NotValidForNameContext { .. } => {
            "it was issued to another name".into()
        }
        CertificateError::Revoked => "it was revoked".into(),
        other => other.to_string(),
    }
}

pub(crate) fn provider() -> Arc<CryptoProvider> {
    #[cfg(feature = "crypto-rustcrypto")]
    let provider = rustls_rustcrypto::provider();
    // It lacks the key exchanges meant for quantum computers. `crypto-aws-lc` has them.
    #[allow(deprecated)]
    #[cfg(all(feature = "crypto-ring", not(feature = "crypto-rustcrypto")))]
    let provider = rustls::crypto::ring::default_provider();
    #[cfg(all(
        feature = "crypto-aws-lc",
        not(any(feature = "crypto-rustcrypto", feature = "crypto-ring"))
    ))]
    let provider = rustls::crypto::aws_lc_rs::default_provider();
    Arc::new(provider)
}
