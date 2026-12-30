//! What a tunnel's certificate says: which hostname the app gets, and who may open it. The CLI writes it, the relay
//! enforces it.

use x509_parser::prelude::*;

/// Every app gets a name directly under this domain
pub const APPS_DOMAIN: &str = "apps.internal.axiom.lucasfehres.nl";
/// Where people come back to after logging in, so no app can have it
const LOGIN_NAME: &str = "login";
/// Envoy only accepts certificates with this on the tunnel port, so that a person's certificate can't open a tunnel
const IDENTITY_PREFIX: &str = "spiffe://tunnels.axiom.lucasfehres.nl/";
const ALLOW_PREFIX: &str = "airlock:allow?";

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct Invalid(String);

fn check(ok: bool, message: impl Into<String>) -> Result<(), Invalid> {
    if ok { Ok(()) } else { Err(Invalid(message.into())) }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Grant {
    name: String,
    groups: Vec<String>,
    users: Vec<String>,
}

impl Grant {
    /// `name` is the first part of the hostname. Someone needs one of the groups, or one of the usernames.
    pub fn new(name: &str, groups: Vec<String>, users: Vec<String>) -> Result<Self, Invalid> {
        check(
            is_name(name) && !name.ends_with('-') && name != LOGIN_NAME,
            format!(
                "the name {name:?} can't be used: it needs 2 to 62 lowercase letters, digits and dashes, \
                 starts with a letter, and isn't {LOGIN_NAME:?}"
            ),
        )?;
        check(
            !groups.is_empty() || !users.is_empty(),
            "the certificate doesn't let anyone in",
        )?;
        for group in &groups {
            check(is_group(group), format!("{group:?} isn't a group name"))?;
        }
        for user in &users {
            check(is_name(user), format!("{user:?} isn't a username"))?;
        }
        Ok(Self {
            name: name.to_owned(),
            groups,
            users,
        })
    }

    pub fn host(&self) -> String {
        format!("{}.{APPS_DOMAIN}", self.name)
    }

    /// The URIs for the certificate's subject alternative names, next to [`Self::host`] as a DNS name
    pub fn uris(&self) -> [String; 2] {
        let groups = self.groups.iter().map(|g| format!("group={g}"));
        let users = self.users.iter().map(|u| format!("user={u}"));
        [
            format!("{IDENTITY_PREFIX}{}", self.name),
            format!("{ALLOW_PREFIX}{}", groups.chain(users).collect::<Vec<_>>().join("&")),
        ]
    }

    /// Reads a certificate, whose signature the caller has checked. Refuses anything it doesn't know, as that could be
    /// a restriction.
    pub fn from_certificate(certificate: &X509Certificate) -> Result<Self, Invalid> {
        let names = certificate
            .subject_alternative_name()
            .ok()
            .flatten()
            .map(|san| san.value.general_names.as_slice())
            .unwrap_or_default();
        let [
            GeneralName::DNSName(host),
            GeneralName::URI(id),
            GeneralName::URI(allow),
        ] = names
        else {
            return Err(Invalid("this isn't a certificate for a tunnel".into()));
        };
        let name = id
            .strip_prefix(IDENTITY_PREFIX)
            .ok_or_else(|| Invalid("this isn't a certificate for a tunnel".into()))?;
        let allow = allow
            .strip_prefix(ALLOW_PREFIX)
            .ok_or_else(|| Invalid("the certificate doesn't say who to let in".into()))?;

        let (mut groups, mut users) = (Vec::new(), Vec::new());
        for rule in allow.split('&') {
            match rule.split_once('=') {
                Some(("group", group)) => groups.push(group.to_owned()),
                Some(("user", user)) => users.push(user.to_owned()),
                _ => return Err(Invalid(format!("the certificate has an unknown rule: {rule:?}"))),
            }
        }
        let grant = Self::new(name, groups, users)?;
        check(
            grant.host() == *host,
            format!("the certificate is for {host}, and not for {}", grant.host()),
        )?;
        Ok(grant)
    }

    pub fn allows(&self, user: &str, groups: &[String]) -> bool {
        self.users.iter().any(|u| u == user) || self.groups.iter().any(|g| groups.contains(g))
    }
}

/// The same rule as for usernames, see docs/Airlock.md
fn is_name(name: &str) -> bool {
    (2..=62).contains(&name.len())
        && name.starts_with(|c: char| c.is_ascii_lowercase())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn is_group(group: &str) -> bool {
    (1..=64).contains(&group.len())
        && group
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'/' | b':'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rcgen::{CertificateParams, KeyPair, SanType};

    fn parse(dns: &str, uris: &[&str]) -> Result<Grant, Invalid> {
        let mut params = CertificateParams::default();
        params.subject_alt_names = vec![SanType::DnsName(dns.try_into().unwrap())];
        for uri in uris {
            params.subject_alt_names.push(SanType::URI((*uri).try_into().unwrap()));
        }
        let certificate = params.self_signed(&KeyPair::generate().unwrap()).unwrap();
        Grant::from_certificate(&parse_x509_certificate(certificate.der()).unwrap().1)
    }

    #[test]
    fn reads_what_it_wrote() {
        let grant = Grant::new("hello", vec!["admin".into(), "family".into()], vec!["lucasf".into()]).unwrap();
        let uris = grant.uris();
        assert_eq!(uris[1], "airlock:allow?group=admin&group=family&user=lucasf");
        assert_eq!(parse(&grant.host(), &[&uris[0], &uris[1]]).unwrap(), grant);
    }

    #[test]
    fn lets_in_a_listed_group_or_user_only() {
        let grant = Grant::new("hello", vec!["family".into()], vec!["lucasf".into()]).unwrap();
        assert!(grant.allows("lucasf", &[]));
        assert!(grant.allows("someone", &["other".into(), "family".into()]));
        assert!(!grant.allows("someone", &["fam".into(), "admin".into()]));
        assert!(!grant.allows("", &[]));
    }

    #[test]
    fn refuses_certificates_that_it_does_not_fully_understand() {
        let (host, id) = (format!("hello.{APPS_DOMAIN}"), format!("{IDENTITY_PREFIX}hello"));
        assert!(parse(&host, &[&id, "airlock:allow?group=admin"]).is_ok());
        for (dns, uris) in [
            (host.as_str(), vec![id.as_str()]),
            (&host, vec![&id, "airlock:allow?"]),
            (&host, vec![&id, "airlock:allow?group="]),
            (&host, vec![&id, "airlock:allow?group=admin&network=home"]),
            (&host, vec![&id, "airlock:allow?group=admin", "airlock:deny?user=x"]),
            (
                &host,
                vec![
                    "spiffe://people.axiom.lucasfehres.nl/hello",
                    "airlock:allow?group=admin",
                ],
            ),
            (
                "davmail.internal.axiom.lucasfehres.nl",
                vec![&id, "airlock:allow?group=admin"],
            ),
            (&format!("other.{APPS_DOMAIN}"), vec![&id, "airlock:allow?group=admin"]),
        ] {
            assert!(parse(dns, &uris).is_err(), "{dns} {uris:?}");
        }
    }

    #[test]
    fn refuses_names_that_are_not_one_label() {
        for name in ["", "login", "Hello", "a.b", "*", "hello-", "1st"] {
            assert!(Grant::new(name, vec!["admin".into()], vec![]).is_err(), "{name:?}");
        }
    }
}
