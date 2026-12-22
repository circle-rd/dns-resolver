use std::collections::{BTreeMap, BTreeSet};
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::sync::Arc;

use secrecy::{ExposeSecret, SecretString};

use crate::acme_dns::RegisteredAccount;
use crate::config::Config;
use crate::endpoint::{EndpointState, PollOutcome};
use crate::error::RegistryError;
use crate::state::{AccountRecord, EndpointRecord, StateFile, VERSION, ZoneRecord};
use crate::types::{Endpoint, Fqdn, Serial, SourceIp, ZoneName};
use crate::zone::render_zone;

pub struct Account {
    pub host: Fqdn,
    pub zone: ZoneName,
    pub username: String,
    pub password: SecretString,
    pub subdomain: String,
    pub fulldomain: Fqdn,
}

impl Account {
    fn from_registered(host: Fqdn, zone: ZoneName, registered: RegisteredAccount) -> Self {
        Self {
            host,
            zone,
            username: registered.username,
            password: registered.password,
            subdomain: registered.subdomain,
            fulldomain: registered.fulldomain,
        }
    }

    pub fn password(&self) -> &str {
        self.password.expose_secret()
    }
}

#[derive(Debug, Clone)]
pub struct EndpointEntry {
    pub zone: ZoneName,
    pub state: EndpointState,
    pub last_success: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct EndpointHealth {
    pub zone: ZoneName,
    pub endpoint: Endpoint,
    pub state: &'static str,
    pub failures: u32,
    pub hosts: usize,
    pub last_success: Option<u64>,
}

/// Effect of a poll: whether the endpoint state changed, and whether its zone's published set changed.
pub struct PollEffect {
    pub state_changed: bool,
    pub published_changed: bool,
    pub zone: ZoneName,
}

#[derive(Clone)]
pub struct Registry {
    config: Arc<Config>,
    endpoints: BTreeMap<Endpoint, EndpointEntry>,
    serials: BTreeMap<ZoneName, Serial>,
    accounts: BTreeMap<Fqdn, Arc<Account>>,
}

impl Registry {
    pub fn restore(config: Arc<Config>, file: StateFile) -> Result<Self, RegistryError> {
        if file.version != VERSION {
            return Err(RegistryError::State(format!(
                "unsupported state version {}",
                file.version
            )));
        }
        let mut stored: BTreeMap<(ZoneName, Endpoint), EndpointState> = BTreeMap::new();
        for record in file.endpoints {
            stored.insert((record.zone, record.endpoint), record.state);
        }
        let mut endpoints = BTreeMap::new();
        for zone in &config.zones {
            for endpoint in &zone.endpoints {
                let state = stored
                    .remove(&(zone.zone.clone(), *endpoint))
                    .unwrap_or(EndpointState::Pending);
                endpoints.insert(
                    *endpoint,
                    EndpointEntry {
                        zone: zone.zone.clone(),
                        state,
                        last_success: None,
                    },
                );
            }
        }
        let mut serials = BTreeMap::new();
        for record in file.zones {
            if config.zones.iter().any(|z| z.zone == record.zone) {
                serials.insert(record.zone, record.serial);
            }
        }
        let mut accounts = BTreeMap::new();
        for record in file.accounts {
            if !config.zones.iter().any(|z| z.zone == record.zone) {
                continue;
            }
            let host = record.host.clone();
            let account = Account {
                host: record.host,
                zone: record.zone,
                username: record.username,
                password: SecretString::from(record.password),
                subdomain: record.subdomain,
                fulldomain: record.fulldomain,
            };
            if accounts.insert(host.clone(), Arc::new(account)).is_some() {
                return Err(RegistryError::State(format!(
                    "duplicate account for {host}"
                )));
            }
        }
        Ok(Self {
            config,
            endpoints,
            serials,
            accounts,
        })
    }

    pub fn to_file(&self) -> StateFile {
        StateFile {
            version: VERSION,
            endpoints: self
                .endpoints
                .iter()
                .map(|(endpoint, entry)| EndpointRecord {
                    zone: entry.zone.clone(),
                    endpoint: *endpoint,
                    state: entry.state.clone(),
                })
                .collect(),
            zones: self
                .serials
                .iter()
                .map(|(zone, serial)| ZoneRecord {
                    zone: zone.clone(),
                    serial: *serial,
                })
                .collect(),
            accounts: self
                .accounts
                .values()
                .map(|a| AccountRecord {
                    host: a.host.clone(),
                    zone: a.zone.clone(),
                    username: a.username.clone(),
                    password: a.password().to_owned(),
                    subdomain: a.subdomain.clone(),
                    fulldomain: a.fulldomain.clone(),
                })
                .collect(),
        }
    }

    pub fn paths(&self) -> &crate::config::Paths {
        &self.config.paths
    }

    pub fn configured_zones(&self) -> BTreeSet<ZoneName> {
        self.config.zones.iter().map(|z| z.zone.clone()).collect()
    }

    pub fn zone_config(&self) -> &[crate::config::ZoneConfig] {
        &self.config.zones
    }

    fn zone_of(&self, ip: SourceIp) -> Option<&ZoneName> {
        self.config
            .zones
            .iter()
            .find(|z| z.endpoints.iter().any(|e| e.ip() == ip.ip()))
            .map(|z| &z.zone)
    }

    fn published(&self, zone: &ZoneName) -> BTreeSet<Fqdn> {
        self.endpoints
            .values()
            .filter(|e| &e.zone == zone)
            .filter_map(|e| e.state.published())
            .flatten()
            .cloned()
            .collect()
    }

    /// Fail-closed gate for storage requests: the source must map to a zone, the host must be
    /// inside that zone and currently published by one of its endpoints.
    pub fn authorize(&self, ip: SourceIp, host: &Fqdn) -> Result<ZoneName, RegistryError> {
        let zone = self.zone_of(ip).cloned().ok_or(RegistryError::Forbidden {
            reason: "unknown source",
        })?;
        if !zone.covers(host) {
            return Err(RegistryError::Forbidden {
                reason: "host outside zone",
            });
        }
        if !self.published(&zone).contains(host) {
            return Err(RegistryError::Forbidden {
                reason: "host not published",
            });
        }
        Ok(zone)
    }

    pub fn lookup(&self, ip: SourceIp, host: &Fqdn) -> Result<Option<Arc<Account>>, RegistryError> {
        self.authorize(ip, host)?;
        Ok(self.accounts.get(host).cloned())
    }

    /// Account owning `username`, only when the source belongs to the account's zone.
    pub fn owner(&self, ip: SourceIp, username: &str) -> Result<Arc<Account>, RegistryError> {
        let zone = self.zone_of(ip).ok_or(RegistryError::Forbidden {
            reason: "unknown source",
        })?;
        self.accounts
            .values()
            .find(|a| a.username == username && &a.zone == zone)
            .cloned()
            .ok_or(RegistryError::Forbidden {
                reason: "unknown account",
            })
    }

    /// Records a newly provisioned account. An account already present for the host wins
    /// (concurrent registration); the returned flag tells whether this call created it.
    pub fn register(
        &mut self,
        ip: SourceIp,
        host: &Fqdn,
        registered: RegisteredAccount,
    ) -> Result<(Arc<Account>, ZoneName, bool), RegistryError> {
        let zone = self.authorize(ip, host)?;
        if let Some(existing) = self.accounts.get(host) {
            return Ok((existing.clone(), zone, false));
        }
        let account = Arc::new(Account::from_registered(
            host.clone(),
            zone.clone(),
            registered,
        ));
        self.accounts.insert(host.clone(), account.clone());
        Ok((account, zone, true))
    }

    pub fn apply_poll(
        &mut self,
        endpoint: Endpoint,
        outcome: PollOutcome,
        now_unix: u64,
    ) -> Result<PollEffect, RegistryError> {
        let max_failures = self.config.max_failures.get();
        let entry = self
            .endpoints
            .get(&endpoint)
            .cloned()
            .ok_or_else(|| RegistryError::State(format!("unknown endpoint {endpoint}")))?;
        let zone = entry.zone.clone();
        let before_hosts = self.published(&zone);
        let previous = entry.state.clone();
        let reported = matches!(outcome, PollOutcome::Reported(_));
        let detail = match &outcome {
            PollOutcome::Failed(detail) => Some(detail.clone()),
            PollOutcome::Reported(_) => None,
        };
        let next = entry.state.clone().apply(outcome, max_failures);

        if let Some(detail) = detail {
            tracing::warn!(
                %endpoint,
                zone = %zone,
                failures = next.failures(),
                max_failures,
                error = %detail,
                "traefik poll failed"
            );
        }
        if previous.label() != "removed" && next.label() == "removed" {
            tracing::warn!(%endpoint, zone = %zone, "endpoint removed, its records are withdrawn");
        } else if reported && previous != next && previous.published().is_none() {
            tracing::info!(%endpoint, zone = %zone, "endpoint healthy");
        }

        let state_changed = previous != next;
        let last_success = if reported {
            Some(now_unix)
        } else {
            entry.last_success
        };
        self.endpoints.insert(
            endpoint,
            EndpointEntry {
                zone: zone.clone(),
                state: next,
                last_success,
            },
        );
        let published_changed = before_hosts != self.published(&zone);
        Ok(PollEffect {
            state_changed,
            published_changed,
            zone,
        })
    }

    pub fn bump(&mut self, zones: &BTreeSet<ZoneName>, now_unix: u32) -> Result<(), RegistryError> {
        for zone in zones {
            let next = Serial::next(self.serials.get(zone).copied(), now_unix)?;
            self.serials.insert(zone.clone(), next);
        }
        Ok(())
    }

    pub fn render_zone(&self, zone: &ZoneName) -> Result<String, RegistryError> {
        let serial = self
            .serials
            .get(zone)
            .copied()
            .ok_or_else(|| RegistryError::State(format!("no serial for zone {zone}")))?;
        let mut hosts: BTreeMap<Fqdn, BTreeSet<Ipv4Addr>> = BTreeMap::new();
        for (endpoint, entry) in &self.endpoints {
            if &entry.zone != zone {
                continue;
            }
            if let Some(published) = entry.state.published() {
                for host in published {
                    hosts.entry(host.clone()).or_default().insert(endpoint.ip());
                }
            }
        }
        let challenges: BTreeMap<Fqdn, Fqdn> = self
            .accounts
            .values()
            .filter(|a| &a.zone == zone)
            .map(|a| (a.host.clone(), a.fulldomain.clone()))
            .collect();
        Ok(render_zone(
            zone,
            serial,
            self.config.host_ip,
            &hosts,
            &challenges,
        ))
    }

    pub fn health(&self) -> Vec<EndpointHealth> {
        self.endpoints
            .iter()
            .map(|(endpoint, entry)| EndpointHealth {
                zone: entry.zone.clone(),
                endpoint: *endpoint,
                state: entry.state.label(),
                failures: entry.state.failures(),
                hosts: entry.state.published().map_or(0, BTreeSet::len),
                last_success: entry.last_success,
            })
            .collect()
    }
}

pub fn zone_path(paths: &crate::config::Paths, zone: &ZoneName) -> PathBuf {
    paths.zone_dir.join(crate::zone::zone_file_name(zone))
}
