//! Talks to YubiKeys: Yubico's `ykman` manages keys, and the `yubikey` crate signs, which ykman can't do for us.

use anyhow::{Context, Result, bail, ensure};
use clap::ValueEnum;
use rcgen::{PublicKeyData, SignatureAlgorithm, SigningKey, SubjectPublicKeyInfo};
use sha2::{Digest, Sha256};
use std::{
    io::Write,
    process::{Command, Stdio},
    thread::sleep,
    time::Duration,
};
use yubikey::piv::{AlgorithmId, RetiredSlotId, SlotId, sign_data};
use zeroize::Zeroizing;

use crate::attestation::{Attestation, KeyType};

pub struct Device {
    serial: u32,
}

impl Device {
    /// Every command names the serial number, so that it can't touch another YubiKey that happens to be plugged in.
    pub fn wait_for(serial: u32, role: &str) -> Result<Self> {
        let mut asked = false;
        loop {
            let out = Command::new("ykman")
                .args(["list", "--serials"])
                .stderr(Stdio::inherit())
                .output()
                .context("can't run ykman, use `nix-shell airlock/shell.nix`")?;
            ensure!(out.status.success(), "`ykman list` failed");
            if String::from_utf8(out.stdout)?
                .lines()
                .any(|l| l.trim() == serial.to_string())
            {
                return Ok(Self { serial });
            }
            if !asked {
                eprintln!("Insert the {role} YubiKey, {serial}");
                asked = true;
            }
            sleep(Duration::from_secs(1));
        }
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut c = Command::new("ykman");
        c.args(["--device", &self.serial.to_string(), "piv"]).args(args);
        c
    }

    fn run(&self, args: &[&str]) -> Result<Vec<u8>> {
        // stdin and stderr stay connected, as ykman asks for the PIN and management key
        let out = self
            .command(args)
            .stderr(Stdio::inherit())
            .stdin(Stdio::inherit())
            .output()?;
        ensure!(out.status.success(), "`ykman piv {}` failed", args.join(" "));
        Ok(out.stdout)
    }

    /// Generating a key destroys the one in the slot, and there is no way to get it back.
    pub fn require_empty(&self, slot: &str) -> Result<()> {
        self.run(&["info"])?; // so that the failures below mean an empty slot, not a broken connection
        for args in [
            ["keys", "info", slot].as_slice(),
            &["keys", "attest", slot, "-"],
            &["certificates", "export", slot, "-"],
        ] {
            if self.command(args).stdin(Stdio::null()).output()?.status.success() {
                bail!(
                    "slot {slot} of YubiKey {} is in use, choose another YubiKey",
                    self.serial
                );
            }
        }
        Ok(())
    }

    pub fn generate(&self, slot: &str, pin: &str, touch: &str) -> Result<()> {
        let args = [
            "keys",
            "generate",
            "--algorithm",
            "eccp256",
            "--pin-policy",
            pin,
            "--touch-policy",
            touch,
            slot,
            "-",
        ];
        self.run(&args).map(drop)
    }

    pub fn attest(&self, slot: &str) -> Result<Attestation> {
        let key = self.run(&["keys", "attest", slot, "-"])?;
        let f9 = self.run(&["certificates", "export", "f9", "-"])?;
        let attestation = Attestation::verify(&key, &f9, slot)?;
        ensure!(
            attestation.serial == self.serial,
            "the attestation is from YubiKey {}",
            attestation.serial
        );
        Ok(attestation)
    }

    pub fn import_certificate(&self, slot: &str, pem: &str) -> Result<()> {
        // via a file, as ykman needs stdin to ask for the management key
        let path = std::env::temp_dir().join(format!("airlock-{}-{slot}.pem", std::process::id()));
        std::fs::File::create_new(&path)?.write_all(pem.as_bytes())?;
        let result = self.run(&[
            "certificates",
            "import",
            slot,
            path.to_str().context("odd temporary directory")?,
        ]);
        std::fs::remove_file(&path)?;
        result.map(drop)
    }

    /// The CA key, for signing certificates
    pub fn signer(&self, slot: CaSlot, attestation: &Attestation) -> Result<Signer> {
        attestation.require_pin_and_touch()?;
        ensure!(attestation.key_type == KeyType::P256, "the CA key must be EC P-256");
        Ok(Signer {
            serial: self.serial,
            slot: slot.id(),
            public: SubjectPublicKeyInfo::from_der(&attestation.spki)?,
            pin: Zeroizing::new(rpassword::prompt_password(format!(
                "PIN of the CA YubiKey, {}: ",
                self.serial
            ))?),
        })
    }
}

/// Where the CA key is
#[derive(Clone, Copy, ValueEnum)]
pub enum CaSlot {
    /// Digital signature
    #[value(name = "9c")]
    Signature,
    /// The first "retired" slot, for when 9c is in use. Browsers and macOS don't use it.
    #[value(name = "82")]
    Retired,
}

impl CaSlot {
    pub fn name(self) -> &'static str {
        match self {
            Self::Signature => "9c",
            Self::Retired => "82",
        }
    }

    fn id(self) -> SlotId {
        match self {
            Self::Signature => SlotId::Signature,
            Self::Retired => SlotId::Retired(RetiredSlotId::R1),
        }
    }
}

pub struct Signer {
    serial: u32,
    slot: SlotId,
    public: SubjectPublicKeyInfo,
    pin: Zeroizing<String>,
}

impl Signer {
    fn sign_on_device(&self, msg: &[u8]) -> Result<Vec<u8>> {
        let mut device = yubikey::YubiKey::open_by_serial(self.serial.into())?;
        // one attempt only, as a few wrong ones block the PIN
        device.verify_pin(self.pin.as_bytes()).context("wrong PIN?")?;
        eprintln!("Touch the CA YubiKey, {}", self.serial);
        let signature = sign_data(&mut device, &Sha256::digest(msg), AlgorithmId::EccP256, self.slot)?;
        Ok(signature.to_vec())
    }
}

impl PublicKeyData for Signer {
    fn der_bytes(&self) -> &[u8] {
        self.public.der_bytes()
    }

    fn algorithm(&self) -> &'static SignatureAlgorithm {
        &rcgen::PKCS_ECDSA_P256_SHA256
    }
}

impl SigningKey for Signer {
    fn sign(&self, msg: &[u8]) -> Result<Vec<u8>, rcgen::Error> {
        self.sign_on_device(msg).map_err(|e| {
            eprintln!("The CA YubiKey didn't sign: {e:#}");
            rcgen::Error::RemoteKeyError
        })
    }
}
