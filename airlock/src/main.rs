//! Enrols YubiKeys and provisions tunnels for Airlock, see docs/Airlock.md

mod attestation;
mod ca;
mod device;

use airlock_tunnel::certificate::Grant;
use anyhow::{Context, Result, ensure};
use clap::{Parser, Subcommand};
use device::{CaSlot, Device};
use rcgen::{KeyPair, PublicKeyData};
use std::{
    fs,
    io::{self, Write},
    os::unix::fs::OpenOptionsExt,
    path::PathBuf,
};

const PEOPLE_SLOT: &str = "9a";

#[derive(Parser)]
#[command(about = "Enrols YubiKeys and provisions tunnels for Airlock (docs/Airlock.md)")]
struct Cli {
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Create the people CA on a YubiKey, preferably one that you then keep offline
    CaInit {
        /// Serial number of the CA YubiKey (`ykman list --serials`)
        #[arg(long)]
        ca_device: u32,
        /// Slot of the CA key
        #[arg(long, value_enum, default_value = "9c")]
        ca_slot: CaSlot,
        /// Where to write the CA certificate
        #[arg(long, default_value = "flux/components/airlock/people-hardware.pem")]
        ca: PathBuf,
        /// Use the key that is already in the slot, after an earlier attempt failed halfway
        #[arg(long)]
        existing_key: bool,
    },
    /// Create a key on someone's YubiKey (slot 9a) and sign a certificate for it
    Enroll {
        /// Name of the person, passed to apps as X-Airlock-User
        name: String,
        /// Serial number of the person's YubiKey (`ykman list --serials`)
        #[arg(long)]
        device: u32,
        /// Serial number of the CA YubiKey
        #[arg(long)]
        ca_device: u32,
        /// Slot of the CA key
        #[arg(long, value_enum, default_value = "9c")]
        ca_slot: CaSlot,
        /// The CA certificate that ca-init wrote
        #[arg(long, default_value = "flux/components/airlock/people-hardware.pem")]
        ca: PathBuf,
        /// Folder for the public keys of everyone who is enrolled
        #[arg(long, default_value = "flux/components/airlock/people-keys")]
        keys: PathBuf,
        /// Days until the certificate expires
        #[arg(long, default_value_t = 365)]
        days: i64,
        /// Use the key that is already in the slot: to renew its certificate, or after a failed attempt
        #[arg(long)]
        existing_key: bool,
        /// Destroy the key that is in the slot, and create a new one
        #[arg(long, conflicts_with = "existing_key")]
        replace_key: bool,
    },
    /// Make a certificate that lets an app outside the cluster serve a hostname through Airlock
    Provision {
        /// First part of the hostname: `hello` becomes hello.apps.internal.axiom.lucasfehres.nl
        name: String,
        /// Group at the login site that may open the app, can be repeated [default: admin, unless there is a --user]
        #[arg(long)]
        group: Vec<String>,
        /// Username that may open the app, can be repeated
        #[arg(long)]
        user: Vec<String>,
        /// Serial number of the CA YubiKey
        #[arg(long)]
        ca_device: u32,
        /// Slot of the CA key
        #[arg(long, value_enum, default_value = "9c")]
        ca_slot: CaSlot,
        /// The CA certificate that ca-init wrote
        #[arg(long, default_value = "flux/components/airlock/people-hardware.pem")]
        ca: PathBuf,
        /// Days until the certificate expires
        #[arg(long, default_value_t = 365)]
        days: i64,
        /// Where to write the certificate and its private key [default: <name>.tunnel.pem, which Git ignores]
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Check the attestation of a key that is already on a YubiKey, and print its pin
    Verify {
        #[arg(long)]
        device: u32,
        #[arg(long, default_value = PEOPLE_SLOT)]
        slot: String,
    },
}

fn main() -> Result<()> {
    match Cli::parse().command {
        Cmd::CaInit {
            ca_device,
            ca_slot,
            ca,
            existing_key,
        } => {
            let device = Device::wait_for(ca_device, "CA")?;
            if !existing_key {
                device.require_empty(ca_slot.name())?;
                confirm(&format!(
                    "Create the people CA in slot {} of YubiKey {ca_device}?",
                    ca_slot.name()
                ))?;
                device.generate(ca_slot.name(), "always", "always")?;
            }
            let pem = ca::create(&device.signer(ca_slot, &device.attest(ca_slot.name())?)?)?;
            device.import_certificate(ca_slot.name(), &pem)?;
            fs::write(&ca, pem)?;
            println!("Wrote the CA certificate to {}. Commit it.", ca.display());
        }
        Cmd::Enroll {
            name,
            device: serial,
            ca_device,
            ca_slot,
            ca,
            keys,
            days,
            existing_key,
            replace_key,
        } => {
            ca::check_name(&name)?;
            if serial == ca_device {
                eprintln!("Note: the CA is on this YubiKey too. Move it to one that you keep offline when you can.");
            }
            let ca_pem = fs::read_to_string(&ca)?;

            let device = Device::wait_for(serial, "person's")?;
            if existing_key {
                confirm(&format!(
                    "Replace the certificate in slot {PEOPLE_SLOT} of YubiKey {serial}, and keep its key?"
                ))?;
            } else {
                // before destroying anything, make sure that the CA can sign for the new key
                let ca_key = Device::wait_for(ca_device, "CA")?.attest(ca_slot.name())?;
                ca::check_belongs(&ca_pem, &ca_key.spki)?;
                let device = Device::wait_for(serial, "person's")?;
                if replace_key {
                    confirm(&format!(
                        "PERMANENTLY DESTROY the key in slot {PEOPLE_SLOT} of YubiKey {serial}, and create one for {name}?\n\
                         Everything that uses the old key stops working, such as macOS login and SSH. This can't be undone."
                    ))?;
                } else {
                    device.require_empty(PEOPLE_SLOT)?;
                    confirm(&format!(
                        "Create a key for {name} in slot {PEOPLE_SLOT} of YubiKey {serial}?"
                    ))?;
                }
                // touching once covers 15 seconds, as browsers open several connections at a time
                device.generate(PEOPLE_SLOT, "once", "cached")?;
            }
            let key = device.attest(PEOPLE_SLOT)?;
            key.require_pin_and_touch()?;

            let ca_key = Device::wait_for(ca_device, "CA")?;
            let ca_key = ca_key.signer(ca_slot, &ca_key.attest(ca_slot.name())?)?;
            let pem = ca::issue(&ca_pem, ca_key, &name, &key.spki, days)?;

            Device::wait_for(serial, "person's")?.import_certificate(PEOPLE_SLOT, &pem)?;
            let (file, public_key) = ca::public_key_file(&name, &key.spki);
            fs::create_dir_all(&keys)?;
            fs::write(keys.join(&file), public_key)?;
            println!("Enrolled, and wrote the public key to {}.", keys.join(&file).display());
            println!("To let this key in, commit that file and add this to flux/components/airlock/people.yaml:\n");
            // no serial number, as the repository is public
            println!(
                "              - {} # {file}, {:?}, firmware {}",
                ca::pin(&key.spki),
                key.key_type,
                key.firmware
            );
        }
        Cmd::Provision {
            name,
            mut group,
            user,
            ca_device,
            ca_slot,
            ca,
            days,
            out,
        } => {
            if group.is_empty() && user.is_empty() {
                group.push("admin".into());
            }
            let grant = Grant::new(&name, group, user)?;
            let ca_pem = fs::read_to_string(&ca).with_context(|| format!("can't read {}", ca.display()))?;
            let out = out.unwrap_or_else(|| format!("{name}.tunnel.pem").into());
            ensure!(!out.exists(), "{} already exists", out.display());

            let key = KeyPair::generate()?;
            let spki = key.subject_public_key_info();
            let ca_key = Device::wait_for(ca_device, "CA")?;
            let ca_key = ca_key.signer(ca_slot, &ca_key.attest(ca_slot.name())?)?;
            let pem = ca::issue_tunnel(&ca_pem, ca_key, &grant, &spki, days)?;

            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&out)
                .with_context(|| format!("can't create {}", out.display()))?;
            file.write_all((pem + &key.serialize_pem()).as_bytes())?;
            println!(
                "Wrote the certificate and its private key to {}. Keep it secret.",
                out.display()
            );
            println!("Whatever serves with it appears at https://{}", grant.host());
            println!("To revoke it, add this to flux/apps/utilities/airlock-tunnels/revoked.txt:\n");
            println!("{} {name}", ca::pin(&spki));
        }
        Cmd::Verify { device, slot } => {
            let key = Device::wait_for(device, "")?.attest(&slot)?;
            println!("Generated on YubiKey {}, firmware {}", key.serial, key.firmware);
            println!(
                "{:?} key, PIN policy {:?}, touch policy {:?}",
                key.key_type, key.pin, key.touch
            );
            println!("Pin: {}", ca::pin(&key.spki));
            key.require_pin_and_touch()?;
        }
    }
    Ok(())
}

fn confirm(question: &str) -> Result<()> {
    eprint!("{question} [y/N] ");
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    ensure!(answer.trim().eq_ignore_ascii_case("y"), "cancelled");
    Ok(())
}
