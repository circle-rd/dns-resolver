use std::collections::BTreeMap;
use std::net::Ipv4Addr;
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::time::Duration;

use crate::error::RegistryError;
use crate::types::{Endpoint, ZoneName};

pub const DEFAULT_REGISTRY_PORT: u16 = 8081;
pub const DEFAULT_ACME_DNS_UPSTREAM: &str = "http://acme-dns:80";
const DEFAULT_POLL: &str = "10s";
const DEFAULT_MAX_FAILURES: u32 = 3;
const MAX_POLL_SECS: u64 = 3600;
const MAX_FAILURES_LIMIT: u32 = 100;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZoneConfig {
    pub zone: ZoneName,
    pub endpoints: Vec<Endpoint>,
}

#[derive(Debug, Clone)]
pub struct Paths {
    pub state_file: PathBuf,
    pub zone_dir: PathBuf,
    pub corefile_fragment: PathBuf,
}

impl Paths {
    pub fn container() -> Self {
        Self {
            state_file: PathBuf::from("/var/lib/dns-resolver/state.json"),
            zone_dir: PathBuf::from("/etc/coredns/zones"),
            corefile_fragment: PathBuf::from("/etc/coredns/zones.conf"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Config {
    pub domain: ZoneName,
    pub host_ip: Ipv4Addr,
    pub zones: Vec<ZoneConfig>,
    pub poll_interval: Duration,
    pub max_failures: NonZeroU32,
    pub registry_port: u16,
    pub acme_dns_upstream: reqwest::Url,
    pub paths: Paths,
}

impl Config {
    pub fn from_env() -> Result<Self, RegistryError> {
        Self::from_lookup(|key| std::env::var(key).ok())
    }

    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, RegistryError> {
        let get = |key: &str| {
            lookup(key)
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty())
        };
        let required =
            |key: &str| get(key).ok_or_else(|| RegistryError::Config(format!("{key} is required")));

        let domain = ZoneName::parse(&required("DOMAIN")?).map_err(|e| var_error("DOMAIN", e))?;
        let host_ip: Ipv4Addr = required("HOST_IP")?
            .parse()
            .map_err(|_| RegistryError::Config("HOST_IP is not an IPv4 address".to_owned()))?;
        let zones = parse_domains(&get("DOMAINS").unwrap_or_default(), &domain)?;
        let poll_interval =
            parse_poll(&get("TRAEFIK_POLL").unwrap_or_else(|| DEFAULT_POLL.to_owned()))?;
        let max_failures = parse_max_failures(get("TRAEFIK_MAX_FAILURES"))?;
        let registry_port = match get("REGISTRY_PORT") {
            None => DEFAULT_REGISTRY_PORT,
            Some(raw) => match raw.parse::<u16>() {
                Ok(p) if p > 0 => p,
                _ => return Err(RegistryError::Config("REGISTRY_PORT is invalid".to_owned())),
            },
        };
        let upstream_raw =
            get("ACME_DNS_UPSTREAM").unwrap_or_else(|| DEFAULT_ACME_DNS_UPSTREAM.to_owned());
        let acme_dns_upstream = reqwest::Url::parse(&upstream_raw)
            .ok()
            .filter(|u| u.scheme() == "http")
            .ok_or_else(|| {
                RegistryError::Config("ACME_DNS_UPSTREAM must be an http URL".to_owned())
            })?;

        Ok(Self {
            domain,
            host_ip,
            zones,
            poll_interval,
            max_failures,
            registry_port,
            acme_dns_upstream,
            paths: Paths::container(),
        })
    }
}

fn var_error(key: &str, err: RegistryError) -> RegistryError {
    RegistryError::Config(format!("{key}: {err}"))
}

/// Grammar: `zone=ip[:port],ip[:port];zone=ip`. Empty input means no zones.
pub fn parse_domains(raw: &str, domain: &ZoneName) -> Result<Vec<ZoneConfig>, RegistryError> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(Vec::new());
    }
    let mut zones: Vec<ZoneConfig> = Vec::new();
    let mut ip_owner: BTreeMap<Ipv4Addr, ZoneName> = BTreeMap::new();

    for segment in raw.split(';') {
        let segment = segment.trim();
        let (zone_raw, endpoints_raw) = segment
            .split_once('=')
            .ok_or_else(|| cfg(format!("entry '{segment}' has no '='")))?;
        let zone = ZoneName::parse(zone_raw.trim()).map_err(|e| var_error("DOMAINS", e))?;

        if zone.covers_zone(domain) || domain.covers_zone(&zone) {
            return Err(cfg(format!(
                "zone {zone} overlaps DOMAIN {domain}; the local zone must not be listed, nor nested with it"
            )));
        }
        if zones.iter().any(|z| z.zone == zone) {
            return Err(cfg(format!("zone {zone} is listed twice")));
        }
        if zones
            .iter()
            .any(|z| z.zone.covers_zone(&zone) || zone.covers_zone(&z.zone))
        {
            return Err(cfg(format!("zone {zone} is nested in another zone")));
        }
        if endpoints_raw.trim().is_empty() {
            return Err(cfg(format!("zone {zone} has no endpoint")));
        }

        let mut endpoints: Vec<Endpoint> = Vec::new();
        for raw_endpoint in endpoints_raw.split(',') {
            let endpoint =
                Endpoint::parse(raw_endpoint.trim()).map_err(|e| var_error("DOMAINS", e))?;
            if endpoints.contains(&endpoint) {
                return Err(cfg(format!("endpoint {endpoint} is listed twice")));
            }
            match ip_owner.get(&endpoint.ip()) {
                Some(owner) if *owner != zone => {
                    return Err(cfg(format!("IP {} belongs to two zones", endpoint.ip())));
                }
                _ => {}
            }
            ip_owner.insert(endpoint.ip(), zone.clone());
            endpoints.push(endpoint);
        }
        zones.push(ZoneConfig { zone, endpoints });
    }
    Ok(zones)
}

fn cfg(message: String) -> RegistryError {
    RegistryError::Config(format!("DOMAINS: {message}"))
}

/// Duration grammar: whole seconds (`10s`) or minutes (`2m`), between 1s and 1h.
pub fn parse_poll(raw: &str) -> Result<Duration, RegistryError> {
    let split = raw.find(|c: char| !c.is_ascii_digit()).unwrap_or(raw.len());
    let (digits, unit) = raw.split_at(split);
    let value: u64 = digits
        .parse()
        .map_err(|_| RegistryError::Config(format!("TRAEFIK_POLL '{raw}' is invalid")))?;
    let secs = match unit {
        "s" => Some(value),
        "m" => value.checked_mul(60),
        _ => None,
    }
    .filter(|s| (1..=MAX_POLL_SECS).contains(s))
    .ok_or_else(|| {
        RegistryError::Config(format!("TRAEFIK_POLL '{raw}' is out of range (1s to 1h)"))
    })?;
    Ok(Duration::from_secs(secs))
}

fn parse_max_failures(raw: Option<String>) -> Result<NonZeroU32, RegistryError> {
    let value = match raw {
        None => DEFAULT_MAX_FAILURES,
        Some(raw) => raw
            .parse::<u32>()
            .map_err(|_| RegistryError::Config("TRAEFIK_MAX_FAILURES is invalid".to_owned()))?,
    };
    if !(1..=MAX_FAILURES_LIMIT).contains(&value) {
        return Err(RegistryError::Config(format!(
            "TRAEFIK_MAX_FAILURES must be between 1 and {MAX_FAILURES_LIMIT}"
        )));
    }
    NonZeroU32::new(value)
        .ok_or_else(|| RegistryError::Config("TRAEFIK_MAX_FAILURES is zero".to_owned()))
}
