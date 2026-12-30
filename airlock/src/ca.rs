//! The hardware people CA: certificates for keys that are proven to be on a YubiKey.

use airlock_tunnel::certificate::Grant;
use anyhow::{Context, Result, ensure};
use base64::{Engine, prelude::BASE64_STANDARD};
use rcgen::{
    BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyUsagePurpose, SanType,
    SigningKey, SubjectPublicKeyInfo,
};
use sha2::{Digest, Sha256};
use time::{Duration, OffsetDateTime};

/// What Envoy passes to apps as X-Airlock-User, followed by the name
const IDENTITY_PREFIX: &str = "spiffe://people.axiom.lucasfehres.nl/";

pub fn create(key: &impl SigningKey) -> Result<String> {
    let mut params = CertificateParams::default();
    params
        .distinguished_name
        .push(DnType::CommonName, "Axiom Airlock people (hardware)");
    params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    params.key_usages = vec![KeyUsagePurpose::KeyCertSign];
    valid_for(&mut params, 3650);
    Ok(params.self_signed(key)?.pem())
}

/// Signs a client certificate. The caller must have verified the key's attestation.
pub fn issue(ca_pem: &str, ca_key: impl SigningKey, name: &str, spki: &[u8], days: i64) -> Result<String> {
    check_name(name)?;
    let id = SanType::URI(format!("{IDENTITY_PREFIX}{name}").try_into()?);
    sign(ca_pem, ca_key, name, vec![id], spki, days)
}

/// Signs a client certificate for an app outside the cluster, that says which hostname it gets and who may open it.
/// It has no name that Airlock accepts from a person, and people also need a pin in Git.
pub fn issue_tunnel(ca_pem: &str, ca_key: impl SigningKey, grant: &Grant, spki: &[u8], days: i64) -> Result<String> {
    let host = grant.host();
    let mut names = vec![SanType::DnsName(host.as_str().try_into()?)];
    for uri in grant.uris() {
        names.push(SanType::URI(uri.try_into()?));
    }
    // a common name has at most 64 characters, which a hostname can exceed
    sign(ca_pem, ca_key, "Airlock tunnel", names, spki, days)
}

fn sign(
    ca_pem: &str,
    ca_key: impl SigningKey,
    common_name: &str,
    names: Vec<SanType>,
    spki: &[u8],
    days: i64,
) -> Result<String> {
    ensure!((1..=825).contains(&days), "the validity must be between 1 and 825 days");
    check_belongs(ca_pem, &ca_key.subject_public_key_info())?;

    let mut params = CertificateParams::default();
    params.distinguished_name.push(DnType::CommonName, common_name);
    params.subject_alt_names = names;
    params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
    valid_for(&mut params, days);

    let issuer = Issuer::from_ca_cert_pem(ca_pem, ca_key)?;
    Ok(params.signed_by(&SubjectPublicKeyInfo::from_der(spki)?, &issuer)?.pem())
}

/// A certificate signed by another key than the CA in Git would only fail later, in the browser
pub fn check_belongs(ca_pem: &str, spki: &[u8]) -> Result<()> {
    let (_, pem) = x509_parser::pem::parse_x509_pem(ca_pem.as_bytes()).context("the CA certificate")?;
    ensure!(
        pem.parse_x509()?.public_key().raw == spki,
        "the CA certificate doesn't belong to the key on the CA YubiKey"
    );
    Ok(())
}

/// The value for Envoy's verify_certificate_spki
pub fn pin(spki: &[u8]) -> String {
    BASE64_STANDARD.encode(Sha256::digest(spki))
}

/// The public key as PEM, and a file name for it. Kept in Git because a pin doesn't show which algorithm its key uses.
pub fn public_key_file(name: &str, spki: &[u8]) -> (String, String) {
    let id: String = Sha256::digest(spki)[..4].iter().map(|b| format!("{b:02x}")).collect();
    let base64 = BASE64_STANDARD.encode(spki);
    let lines: Vec<_> = base64
        .as_bytes()
        .chunks(64)
        .map(|l| str::from_utf8(l).expect("base64 is ASCII"))
        .collect();
    let pem = format!(
        "-----BEGIN PUBLIC KEY-----\n{}\n-----END PUBLIC KEY-----\n",
        lines.join("\n")
    );
    (format!("{name}-{id}.pem"), pem)
}

pub fn check_name(name: &str) -> Result<()> {
    ensure!(
        name.len() >= 2
            && name.len() <= 62
            && name.starts_with(|c: char| c.is_ascii_lowercase())
            && name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'),
        "a name has 2 to 62 lowercase letters, digits and dashes, and starts with a letter"
    );
    Ok(())
}

fn valid_for(params: &mut CertificateParams, days: i64) {
    let now = OffsetDateTime::now_utc();
    // tolerate clocks that are slightly behind
    params.not_before = now - Duration::minutes(5);
    params.not_after = now + Duration::days(days);
}

#[cfg(test)]
mod tests {
    use super::*;
    use rcgen::{KeyPair, PublicKeyData};
    use x509_parser::prelude::*;

    #[test]
    fn issues_a_client_certificate_for_the_given_key() {
        let (ca_key, key) = (KeyPair::generate().unwrap(), KeyPair::generate().unwrap());
        let spki = key.subject_public_key_info();
        let ca_pem = create(&ca_key).unwrap();
        let pem = issue(&ca_pem, &ca_key, "lucas", &spki, 365).unwrap();

        let (_, ca) = parse_x509_pem(ca_pem.as_bytes()).unwrap();
        let ca = ca.parse_x509().unwrap();
        let (_, cert) = parse_x509_pem(pem.as_bytes()).unwrap();
        let cert = cert.parse_x509().unwrap();
        cert.verify_signature(Some(ca.public_key())).unwrap();
        assert!(ca.is_ca() && !cert.is_ca());
        assert_eq!(cert.public_key().raw, spki);
        let san = cert.subject_alternative_name().unwrap().unwrap();
        assert_eq!(
            san.value.general_names,
            [GeneralName::URI("spiffe://people.axiom.lucasfehres.nl/lucas")]
        );
        let eku = cert.extended_key_usage().unwrap().unwrap();
        assert!(eku.value.client_auth && !eku.value.server_auth && !eku.value.any);
    }

    #[test]
    fn issues_a_tunnel_certificate_that_airlock_can_read() {
        let (ca_key, key) = (KeyPair::generate().unwrap(), KeyPair::generate().unwrap());
        let ca_pem = create(&ca_key).unwrap();
        let grant = Grant::new("hello", vec!["admin".into()], vec!["lucasf".into()]).unwrap();
        let pem = issue_tunnel(&ca_pem, &ca_key, &grant, &key.subject_public_key_info(), 365).unwrap();

        let (_, cert) = parse_x509_pem(pem.as_bytes()).unwrap();
        let cert = cert.parse_x509().unwrap();
        assert_eq!(Grant::from_certificate(&cert).unwrap(), grant);
        assert!(!cert.is_ca());
        let san = cert.subject_alternative_name().unwrap().unwrap();
        assert!(!format!("{san:?}").contains(IDENTITY_PREFIX));
    }

    #[test]
    fn writes_the_public_key_as_pem() {
        let key = KeyPair::generate().unwrap();
        let (file, pem) = public_key_file("lucas", &key.subject_public_key_info());
        assert!(file.starts_with("lucas-") && file.ends_with(".pem"));
        assert_eq!(pem, key.public_key_pem().replace("\r\n", "\n"));
    }

    #[test]
    fn refuses_a_ca_certificate_of_another_key() {
        let [ca_key, other, key] = std::array::from_fn(|_| KeyPair::generate().unwrap());
        let ca_pem = create(&ca_key).unwrap();
        assert!(issue(&ca_pem, &other, "lucas", &key.subject_public_key_info(), 365).is_err());
    }

    #[test]
    fn refuses_names_that_could_become_another_identity() {
        for name in ["", "Lucas", "../root", "lucas/admin", "a b"] {
            assert!(check_name(name).is_err(), "{name:?}");
        }
    }
}
