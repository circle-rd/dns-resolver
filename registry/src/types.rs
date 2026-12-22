use std::fmt;
use std::net::{Ipv4Addr, SocketAddr};

use serde::{Deserialize, Serialize};

use crate::error::{RegistryError, invalid};

pub const DEFAULT_TRAEFIK_PORT: u16 = 8080;
pub const TXT_LEN: usize = 43;

const MAX_FQDN_LEN: usize = 253;
const MAX_LABEL_LEN: usize = 63;
const CHALLENGE_PREFIX: &str = "_acme-challenge.";
/// `hostmaster.` (the SOA rname) is the longest prefix added to a zone: a zone above this length
/// makes the derived names exceed 253 characters.
const MAX_ZONE_LEN: usize = MAX_FQDN_LEN - "hostmaster.".len();

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Fqdn(String);

impl Fqdn {
    pub fn parse(raw: &str) -> Result<Self, RegistryError> {
        let name = raw.strip_suffix('.').unwrap_or(raw).to_ascii_lowercase();
        if name.is_empty() || name.len() > MAX_FQDN_LEN {
            return Err(invalid("fqdn", "length out of range"));
        }
        for label in name.split('.') {
            validate_label(label)?;
        }
        Ok(Self(name))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Refuses a host whose `_acme-challenge.` owner name would exceed the DNS length limit.
    pub fn ensure_challenge_room(&self) -> Result<(), RegistryError> {
        if CHALLENGE_PREFIX.len() + self.0.len() > MAX_FQDN_LEN {
            return Err(invalid("fqdn", "host too long for its ACME challenge name"));
        }
        Ok(())
    }
}

fn validate_label(label: &str) -> Result<(), RegistryError> {
    let bytes = label.as_bytes();
    let length_ok = (1..=MAX_LABEL_LEN).contains(&bytes.len());
    let edges_ok = bytes.first() != Some(&b'-') && bytes.last() != Some(&b'-');
    let chars_ok = bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-');
    if length_ok && edges_ok && chars_ok {
        Ok(())
    } else {
        Err(invalid("fqdn", format!("invalid label '{label}'")))
    }
}

impl TryFrom<String> for Fqdn {
    type Error = RegistryError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}

impl From<Fqdn> for String {
    fn from(value: Fqdn) -> Self {
        value.0
    }
}

impl fmt::Display for Fqdn {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A zone apex. Always at least two labels.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ZoneName(Fqdn);

impl ZoneName {
    pub fn parse(raw: &str) -> Result<Self, RegistryError> {
        let fqdn = Fqdn::parse(raw)?;
        if !fqdn.as_str().contains('.') {
            return Err(invalid("zone", "zone needs at least two labels"));
        }
        if fqdn.as_str().len() > MAX_ZONE_LEN {
            return Err(invalid(
                "zone",
                "zone name too long for its SOA and NS names",
            ));
        }
        Ok(Self(fqdn))
    }

    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }

    /// The authoritative nameserver host published by the registry (`ns.<zone>`). Traefik hosts
    /// never publish it.
    pub fn nameserver(&self) -> Fqdn {
        Fqdn(format!("ns.{}", self.as_str()))
    }

    pub fn covers(&self, name: &Fqdn) -> bool {
        self.covers_str(name.as_str())
    }

    pub fn covers_zone(&self, other: &ZoneName) -> bool {
        self.covers_str(other.as_str())
    }

    fn covers_str(&self, host: &str) -> bool {
        let zone = self.as_str();
        host == zone || host.strip_suffix(zone).is_some_and(|p| p.ends_with('.'))
    }
}

impl TryFrom<String> for ZoneName {
    type Error = RegistryError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}

impl From<ZoneName> for String {
    fn from(value: ZoneName) -> Self {
        value.0.into()
    }
}

impl fmt::Display for ZoneName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A Traefik API endpoint, IPv4 only. The IP is also the address published for hosts it reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Endpoint {
    ip: Ipv4Addr,
    port: u16,
}

impl Endpoint {
    pub fn parse(raw: &str) -> Result<Self, RegistryError> {
        let (ip_raw, port_raw) = match raw.split_once(':') {
            Some((ip, port)) => (ip, Some(port)),
            None => (raw, None),
        };
        let ip: Ipv4Addr = ip_raw
            .parse()
            .map_err(|_| invalid("endpoint", format!("'{raw}' is not an IPv4 address")))?;
        let port = match port_raw {
            None => DEFAULT_TRAEFIK_PORT,
            Some(port) => match port.parse::<u16>() {
                Ok(p) if p > 0 => p,
                _ => return Err(invalid("endpoint", format!("invalid port in '{raw}'"))),
            },
        };
        Ok(Self { ip, port })
    }

    pub fn ip(&self) -> Ipv4Addr {
        self.ip
    }
}

impl TryFrom<String> for Endpoint {
    type Error = RegistryError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}

impl From<Endpoint> for String {
    fn from(value: Endpoint) -> Self {
        value.to_string()
    }
}

impl fmt::Display for Endpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.ip, self.port)
    }
}

/// Source address of an inbound request. IPv6 is refused at the boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SourceIp(Ipv4Addr);

impl SourceIp {
    pub fn from_peer(peer: SocketAddr) -> Result<Self, RegistryError> {
        match peer {
            SocketAddr::V4(v4) => Ok(Self(*v4.ip())),
            SocketAddr::V6(_) => Err(RegistryError::Forbidden {
                reason: "non-IPv4 source",
            }),
        }
    }

    pub fn ip(&self) -> Ipv4Addr {
        self.0
    }
}

/// SOA serial. Strictly increasing: each bump is at least the previous value plus one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Serial(u32);

impl Serial {
    pub fn next(previous: Option<Serial>, now_unix: u32) -> Result<Self, RegistryError> {
        let floor = match previous {
            None => 0,
            Some(prev) => prev
                .0
                .checked_add(1)
                .ok_or_else(|| RegistryError::State("zone serial exhausted".to_owned()))?,
        };
        Ok(Self(now_unix.max(floor)))
    }

    pub fn get(self) -> u32 {
        self.0
    }
}

/// acme-dns TXT value: exactly 43 characters from the base64url alphabet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TxtValue(String);

impl TxtValue {
    pub fn parse(raw: &str) -> Result<Self, RegistryError> {
        let valid = raw.len() == TXT_LEN
            && raw
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
        if valid {
            Ok(Self(raw.to_owned()))
        } else {
            Err(invalid("txt", "expected 43 base64url characters"))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::{Fqdn, ZoneName};

    fn long_name(labels: &[usize]) -> String {
        labels
            .iter()
            .map(|len| "a".repeat(*len))
            .collect::<Vec<_>>()
            .join(".")
    }

    #[test]
    fn challenge_owner_must_fit_the_dns_limit() {
        let fits = Fqdn::parse(&long_name(&[63, 63, 63, 45])).expect("host");
        assert_eq!(fits.as_str().len(), 237);
        assert!(fits.ensure_challenge_room().is_ok());
        let too_long = Fqdn::parse(&long_name(&[63, 63, 63, 46])).expect("host");
        assert!(too_long.ensure_challenge_room().is_err());
    }

    #[test]
    fn zone_must_leave_room_for_soa_names() {
        let fits = ZoneName::parse(&long_name(&[63, 63, 63, 50])).expect("zone");
        assert_eq!(fits.as_str().len(), 242);
        assert!(ZoneName::parse(&long_name(&[63, 63, 63, 51])).is_err());
    }

    #[test]
    fn nameserver_host_is_ns_under_zone() {
        let zone = ZoneName::parse("a.com").expect("zone");
        assert_eq!(zone.nameserver().as_str(), "ns.a.com");
    }
}
