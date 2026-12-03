//! Pre-flight checks on a `Client-Cert` PEM bundle before it becomes a TLS
//! identity: the leaf must be an end-entity certificate usable for TLS client
//! authentication and inside its validity window.

use std::time::SystemTime;

use rustls::pki_types::CertificateDer;
use rustls::pki_types::pem::PemObject;
use x509_cert::der::Decode;
use x509_cert::der::oid::AssociatedOid;
use x509_cert::der::oid::db::rfc5280::{ANY_EXTENDED_KEY_USAGE, ID_KP_CLIENT_AUTH};
use x509_cert::ext::pkix::{BasicConstraints, ExtendedKeyUsage, KeyUsage};
use x509_cert::{Certificate, TbsCertificate};

const MALFORMED: &str = "client certificate is malformed";

// The leaf of a PEM bundle checked for TLS client authentication, failing
// with why it was refused, which the guest reads.
pub fn validate_bundle(pem: &[u8]) -> Result<(), &'static str> {
    // only the first block is the identity; the chain after it is the peer's to evaluate
    let leaf = match CertificateDer::pem_slice_iter(pem).next() {
        None => return Err("client certificate bundle contains no certificate"),
        Some(Err(_)) => return Err(MALFORMED),
        Some(Ok(der)) => der,
    };
    let certificate = Certificate::from_der(&leaf).map_err(|_decode| MALFORMED)?;
    let tbs = certificate.tbs_certificate();

    if let Some(constraints) = extension::<BasicConstraints>(tbs)?
        && constraints.ca
    {
        return Err("client certificate is a CA certificate");
    }

    // RFC 5280 §4.2.1.12 constrains use only "if the extension is present":
    // a certificate with no EKU may serve any purpose.
    if let Some(eku) = extension::<ExtendedKeyUsage>(tbs)?
        && !eku.0.iter().any(|oid| *oid == ID_KP_CLIENT_AUTH || *oid == ANY_EXTENDED_KEY_USAGE)
    {
        return Err("client certificate extended key usage does not permit client authentication");
    }

    // TLS client authentication signs `CertificateVerify`; a key usage that
    // excludes signing can never complete the handshake.
    if let Some(usage) = extension::<KeyUsage>(tbs)?
        && !usage.digital_signature()
    {
        return Err("client certificate key usage does not permit signing");
    }

    let now = SystemTime::now();
    let validity = tbs.validity();
    if now < validity.not_before.to_system_time() {
        return Err("client certificate is not yet valid");
    }
    if now > validity.not_after.to_system_time() {
        return Err("client certificate has expired");
    }

    Ok(())
}

// malformed when duplicated or undecodable; criticality is irrelevant here
fn extension<'a, T>(tbs: &'a TbsCertificate) -> Result<Option<T>, &'static str>
where
    T: Decode<'a> + AssociatedOid,
{
    tbs.get_extension::<T>()
        .map(|found| found.map(|(_critical, value)| value))
        .map_err(|_decode| MALFORMED)
}
