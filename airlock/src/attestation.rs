//! Checks that a key was generated on a YubiKey, and can't leave it.
//!
//! The YubiKey signs a certificate for the key in a slot with its own attestation key (slot f9), which Yubico signed
//! at the factory. It refuses to do so for imported keys.

use anyhow::{Context, Result, bail, ensure};
use x509_parser::{prelude::*, public_key::PublicKey};

const YUBICO_CAS: &[u8] = include_bytes!("../yubico-piv-cas.pem");

const FIRMWARE: &str = "1.3.6.1.4.1.41482.3.3";
const SERIAL: &str = "1.3.6.1.4.1.41482.3.7";
const POLICY: &str = "1.3.6.1.4.1.41482.3.8";

const RSA: &str = "1.2.840.113549.1.1.1";
const EC_PUBLIC_KEY: &str = "1.2.840.10045.2.1";
const P256: &str = "1.2.840.10045.3.1.7";

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PinPolicy {
    Never,
    Once,
    Always,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TouchPolicy {
    Never,
    Always,
    Cached,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum KeyType {
    P256,
    Rsa,
}

#[derive(Debug)]
pub struct Attestation {
    pub key_type: KeyType,
    pub serial: u32,
    pub firmware: String,
    pub pin: PinPolicy,
    pub touch: TouchPolicy,
    /// DER encoded SubjectPublicKeyInfo of the attested key
    pub spki: Vec<u8>,
}

impl Attestation {
    /// Verifies the attestation of `slot` (such as "9a") against Yubico's CAs.
    pub fn verify(slot_pem: &[u8], f9_pem: &[u8], slot: &str) -> Result<Self> {
        Self::verify_with(slot_pem, f9_pem, slot, YUBICO_CAS)
    }

    fn verify_with(slot_pem: &[u8], f9_pem: &[u8], slot: &str, cas: &[u8]) -> Result<Self> {
        let f9_pem = read_pem(f9_pem).context("the attestation key's certificate (f9)")?;
        let f9 = f9_pem.parse_x509()?;
        let slot_pem = read_pem(slot_pem).context("the attestation")?;
        let key = slot_pem.parse_x509()?;

        // Exactly CA -> f9 -> key. With a longer chain, someone could sign a fake attestation with a real attested key.
        let mut trusted = false;
        for ca in Pem::iter_from_buffer(cas) {
            let ca = ca?;
            let ca = ca.parse_x509()?;
            trusted |= f9.issuer() == ca.subject() && f9.verify_signature(Some(ca.public_key())).is_ok();
        }
        ensure!(
            trusted,
            "the attestation key isn't signed by Yubico's PIV CAs, so this may not be a YubiKey"
        );
        ensure!(
            key.issuer() == f9.subject() && key.verify_signature(Some(f9.public_key())).is_ok(),
            "the attestation isn't signed by this YubiKey's attestation key"
        );

        let name = key
            .subject()
            .iter_common_name()
            .next()
            .and_then(|n| n.as_str().ok())
            .unwrap_or_default();
        ensure!(
            name == format!("YubiKey PIV Attestation {slot}"),
            "expected an attestation for slot {slot}, got \"{name}\""
        );

        let spki = key.public_key();
        let curve = spki
            .algorithm
            .parameters
            .as_ref()
            .and_then(|p| p.as_oid().ok())
            .map(|o| o.to_id_string());
        let algorithm = spki.algorithm.algorithm.to_id_string();
        let key_type = match (algorithm.as_str(), curve.as_deref(), spki.parsed()?) {
            (EC_PUBLIC_KEY, Some(P256), _) => KeyType::P256,
            (RSA, _, PublicKey::RSA(k)) if k.key_size() >= 2048 => KeyType::Rsa,
            _ => bail!("expected an EC P-256 or RSA (2048 bit or longer) key, got {algorithm} {curve:?}"),
        };

        let &[pin, touch] = extension(&key, POLICY)? else {
            bail!("malformed PIN and touch policy")
        };
        let &[major, minor, patch] = extension(&key, FIRMWARE)? else {
            bail!("malformed firmware version")
        };
        let (_, serial) = x509_parser::der_parser::parse_der(extension(&key, SERIAL)?).context("malformed serial")?;

        Ok(Self {
            key_type,
            serial: serial.as_u32().context("malformed serial")?,
            firmware: format!("{major}.{minor}.{patch}"),
            pin: match pin {
                1 => PinPolicy::Never,
                2 => PinPolicy::Once,
                3 => PinPolicy::Always,
                // such as the biometric ones, which Airlock hasn't been tested with
                p => bail!("unsupported PIN policy {p}"),
            },
            touch: match touch {
                1 => TouchPolicy::Never,
                2 => TouchPolicy::Always,
                3 => TouchPolicy::Cached,
                t => bail!("unsupported touch policy {t}"),
            },
            spki: spki.raw.to_vec(),
        })
    }

    /// Malware on a computer could use a key without PIN or touch unnoticed.
    pub fn require_pin_and_touch(&self) -> Result<()> {
        ensure!(self.pin != PinPolicy::Never, "this key works without a PIN");
        ensure!(self.touch != TouchPolicy::Never, "this key works without a touch");
        Ok(())
    }
}

fn read_pem(data: &[u8]) -> Result<Pem> {
    Pem::iter_from_buffer(data)
        .next()
        .context("no PEM block found")?
        .map_err(Into::into)
}

fn extension<'a>(cert: &X509Certificate<'a>, oid: &str) -> Result<&'a [u8]> {
    cert.extensions()
        .iter()
        .find(|e| e.oid.to_id_string() == oid)
        .map(|e| e.value)
        .with_context(|| format!("the attestation lacks extension {oid}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rcgen::{CertificateParams, CustomExtension, DnType, Issuer, KeyPair};

    const F9: &[u8] = include_bytes!("../testdata/yubikey-f9.pem");
    const KEY: &[u8] = include_bytes!("../testdata/yubikey-9a.pem");
    const OTHER_F9: &[u8] = include_bytes!("../testdata/other-root-f9.pem");
    const OTHER_KEY: &[u8] = include_bytes!("../testdata/other-root-9a.pem");

    fn error(r: Result<impl std::fmt::Debug>) -> String {
        format!("{:#}", r.unwrap_err())
    }

    #[test]
    fn accepts_a_real_yubikey() {
        let a = Attestation::verify(KEY, F9, "9a").unwrap();
        assert_eq!((a.serial, a.firmware.as_str()), (15732500, "5.4.3"));
        assert_eq!((a.pin, a.touch), (PinPolicy::Once, TouchPolicy::Never));
        assert!(error(a.require_pin_and_touch()).contains("without a touch"));
    }

    #[test]
    fn rejects_other_roots_mixed_chains_and_slots() {
        assert!(error(Attestation::verify(OTHER_KEY, OTHER_F9, "9a")).contains("isn't signed by Yubico"));
        assert!(error(Attestation::verify(OTHER_KEY, F9, "9a")).contains("isn't signed by this YubiKey"));
        assert!(error(Attestation::verify(KEY, OTHER_F9, "9a")).contains("isn't signed by Yubico"));
        assert!(error(Attestation::verify(KEY, F9, "9c")).contains("slot 9c"));
    }

    fn attested(name: &str, policy: [u8; 2]) -> CertificateParams {
        let mut p = CertificateParams::default();
        p.distinguished_name.push(DnType::CommonName, name);
        p.custom_extensions = vec![
            CustomExtension::from_oid_content(&[1, 3, 6, 1, 4, 1, 41482, 3, 3], vec![5, 7, 4]),
            CustomExtension::from_oid_content(&[1, 3, 6, 1, 4, 1, 41482, 3, 7], vec![2, 1, 42]),
            CustomExtension::from_oid_content(&[1, 3, 6, 1, 4, 1, 41482, 3, 8], policy.to_vec()),
        ];
        p
    }

    #[test]
    fn rejects_an_attestation_signed_by_an_attested_key() {
        // a genuine YubiKey (CA -> f9 -> key), whose owner uses `key` to sign an attestation for a software key
        let [ca, f9, key, software] =
            std::array::from_fn(|_| KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap());
        let mut params = CertificateParams::default();
        params.distinguished_name.push(DnType::CommonName, "CA");
        let ca_pem = params.self_signed(&ca).unwrap().pem();
        let ca = Issuer::new(params, ca);

        let mut params = CertificateParams::default();
        params
            .distinguished_name
            .push(DnType::CommonName, "Yubico PIV Attestation");
        let f9_pem = params.signed_by(&f9, &ca).unwrap().pem();
        let f9 = Issuer::new(params, f9);

        let params = attested("YubiKey PIV Attestation 9a", [2, 3]);
        let key_pem = params.signed_by(&key, &f9).unwrap().pem();
        let key = Issuer::new(params, key);
        let fake = attested("YubiKey PIV Attestation 9a", [2, 3])
            .signed_by(&software, &key)
            .unwrap()
            .pem();

        let check = |k: &str, f: &str| Attestation::verify_with(k.as_bytes(), f.as_bytes(), "9a", ca_pem.as_bytes());
        let genuine = check(&key_pem, &f9_pem).unwrap();
        assert_eq!((genuine.serial, genuine.touch), (42, TouchPolicy::Cached));
        genuine.require_pin_and_touch().unwrap();
        assert!(error(check(&fake, &key_pem)).contains("isn't signed by Yubico"));
        assert!(error(check(&fake, &f9_pem)).contains("isn't signed by this YubiKey"));
    }

    #[test]
    fn requires_a_pin() {
        let mut a = Attestation::verify(KEY, F9, "9a").unwrap();
        a.touch = TouchPolicy::Cached;
        a.require_pin_and_touch().unwrap();
        a.pin = PinPolicy::Never;
        assert!(error(a.require_pin_and_touch()).contains("without a PIN"));
    }
}
