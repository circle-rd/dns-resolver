use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use tokio::sync::{mpsc, oneshot, watch};

use crate::acme_dns::RegisteredAccount;
use crate::atomic::{run_blocking, write_atomic};
use crate::config::Config;
use crate::endpoint::PollOutcome;
use crate::error::RegistryError;
use crate::registry::{Account, EndpointHealth, Registry, zone_path};
use crate::state;
use crate::types::{Endpoint, Fqdn, SourceIp, ZoneName};
use crate::zone::render_corefile_fragment;

type Reply<T> = oneshot::Sender<Result<T, RegistryError>>;

pub enum Command {
    Poll {
        endpoint: Endpoint,
        outcome: PollOutcome,
        reply: Reply<()>,
    },
    Lookup {
        ip: SourceIp,
        host: Fqdn,
        reply: Reply<Option<Arc<Account>>>,
    },
    Register {
        ip: SourceIp,
        host: Fqdn,
        account: RegisteredAccount,
        reply: Reply<Arc<Account>>,
    },
    Owner {
        ip: SourceIp,
        username: String,
        reply: Reply<Arc<Account>>,
    },
    Health {
        reply: Reply<Vec<EndpointHealth>>,
    },
}

#[derive(Clone)]
pub struct RegistryHandle {
    tx: mpsc::Sender<Command>,
}

impl RegistryHandle {
    async fn request<T>(
        &self,
        build: impl FnOnce(Reply<T>) -> Command,
    ) -> Result<T, RegistryError> {
        let (tx, rx) = oneshot::channel();
        self.tx
            .send(build(tx))
            .await
            .map_err(|_| RegistryError::Stopped)?;
        rx.await.map_err(|_| RegistryError::Stopped)?
    }

    pub async fn poll(
        &self,
        endpoint: Endpoint,
        outcome: PollOutcome,
    ) -> Result<(), RegistryError> {
        self.request(|reply| Command::Poll {
            endpoint,
            outcome,
            reply,
        })
        .await
    }

    pub async fn lookup(
        &self,
        ip: SourceIp,
        host: Fqdn,
    ) -> Result<Option<Arc<Account>>, RegistryError> {
        self.request(|reply| Command::Lookup { ip, host, reply })
            .await
    }

    pub async fn register(
        &self,
        ip: SourceIp,
        host: Fqdn,
        account: RegisteredAccount,
    ) -> Result<Arc<Account>, RegistryError> {
        self.request(|reply| Command::Register {
            ip,
            host,
            account,
            reply,
        })
        .await
    }

    pub async fn owner(
        &self,
        ip: SourceIp,
        username: String,
    ) -> Result<Arc<Account>, RegistryError> {
        self.request(|reply| Command::Owner {
            ip,
            username,
            reply,
        })
        .await
    }

    pub async fn health(&self) -> Result<Vec<EndpointHealth>, RegistryError> {
        self.request(|reply| Command::Health { reply }).await
    }
}

enum CommitError {
    /// State or validation failure: nothing changed, the caller gets the error.
    Rejected(RegistryError),
    /// Zone file write failed after the state was persisted: the actor stops (fail loud).
    /// Restart rebuilds zone files from the persisted state.
    ZoneWrite(RegistryError),
}

pub struct Actor {
    registry: Registry,
}

pub fn now_unix() -> Result<u64, RegistryError> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .map_err(|_| RegistryError::State("system clock before epoch".to_owned()))
}

fn now_serial() -> Result<u32, RegistryError> {
    u32::try_from(now_unix()?).map_err(|_| RegistryError::State("clock out of range".to_owned()))
}

/// Restores state, bumps every configured zone serial, writes zone files and the Corefile
/// fragment. Runs before CoreDNS starts, so zones exist with SOA and NS.
pub async fn bootstrap(config: Arc<Config>) -> Result<Registry, RegistryError> {
    let file = state::load(&config.paths.state_file).await?;
    let mut registry = Registry::restore(config.clone(), file)?;
    let zones = registry.configured_zones();
    registry.bump(&zones, now_serial()?)?;
    state::save(&config.paths.state_file, registry.to_file()).await?;

    let zone_dir = config.paths.zone_dir.clone();
    run_blocking("create zone directory", move || {
        std::fs::create_dir_all(&zone_dir).map_err(|source| RegistryError::Io {
            what: "create zone directory",
            source,
        })
    })
    .await?;
    for zone in &zones {
        write_zone(&registry, zone).await?;
    }
    let fragment = render_corefile_fragment(registry.zone_config(), &config.paths.zone_dir);
    let fragment_path = config.paths.corefile_fragment.clone();
    run_blocking("write corefile fragment", move || {
        write_atomic(&fragment_path, fragment.as_bytes(), 0o644)
    })
    .await?;
    tracing::info!(zones = zones.len(), "zone files written");
    Ok(registry)
}

async fn write_zone(registry: &Registry, zone: &ZoneName) -> Result<(), RegistryError> {
    let text = registry.render_zone(zone)?;
    let path = zone_path(registry.paths(), zone);
    run_blocking("write zone file", move || {
        write_atomic(&path, text.as_bytes(), 0o644)
    })
    .await
}

pub fn spawn(
    registry: Registry,
    shutdown: watch::Receiver<bool>,
) -> (
    RegistryHandle,
    impl std::future::Future<Output = Result<(), RegistryError>>,
) {
    let (tx, rx) = mpsc::channel(128);
    let actor = Actor { registry };
    (RegistryHandle { tx }, actor.run(rx, shutdown))
}

impl Actor {
    async fn run(
        mut self,
        mut rx: mpsc::Receiver<Command>,
        mut shutdown: watch::Receiver<bool>,
    ) -> Result<(), RegistryError> {
        loop {
            tokio::select! {
                biased;
                _ = shutdown.changed() => break,
                command = rx.recv() => {
                    let Some(command) = command else { break };
                    self.handle(command).await?;
                }
            }
        }
        Ok(())
    }

    /// Returns Err only for a fatal condition that must stop the actor.
    async fn handle(&mut self, command: Command) -> Result<(), RegistryError> {
        match command {
            Command::Lookup { ip, host, reply } => {
                let _ = reply.send(self.registry.lookup(ip, &host));
            }
            Command::Owner {
                ip,
                username,
                reply,
            } => {
                let _ = reply.send(self.registry.owner(ip, &username));
            }
            Command::Health { reply } => {
                let _ = reply.send(Ok(self.registry.health()));
            }
            Command::Poll {
                endpoint,
                outcome,
                reply,
            } => {
                let mut next = self.registry.clone();
                let effect = match next.apply_poll(endpoint, outcome, now_unix()?) {
                    Ok(effect) => effect,
                    Err(err) => {
                        let _ = reply.send(Err(err));
                        return Ok(());
                    }
                };
                let zones = if effect.published_changed {
                    BTreeSet::from([effect.zone.clone()])
                } else {
                    BTreeSet::new()
                };
                let result = if effect.state_changed || !zones.is_empty() {
                    self.transact(next, zones, effect.state_changed).await
                } else {
                    self.registry = next;
                    Ok(())
                };
                return self.finish(result, reply, ()).map_err(|e| {
                    tracing::error!(error = %e, "zone write failed, registry stopping");
                    e
                });
            }
            Command::Register {
                ip,
                host,
                account,
                reply,
            } => {
                let mut next = self.registry.clone();
                let (created, zone, is_new) = match next.register(ip, &host, account) {
                    Ok(v) => v,
                    Err(err) => {
                        let _ = reply.send(Err(err));
                        return Ok(());
                    }
                };
                if !is_new {
                    tracing::info!(host = %host, "account already present, reusing it");
                    let _ = reply.send(Ok(created));
                    return Ok(());
                }
                let result = self.transact(next, BTreeSet::from([zone]), true).await;
                return self.finish(result, reply, created).map_err(|e| {
                    tracing::error!(error = %e, "zone write failed, registry stopping");
                    e
                });
            }
        }
        Ok(())
    }

    /// Persists the next state, then writes the zone files of changed zones.
    /// The in-memory state is replaced only when every write succeeded.
    async fn transact(
        &mut self,
        mut next: Registry,
        zones: BTreeSet<ZoneName>,
        persist: bool,
    ) -> Result<(), CommitError> {
        next.bump(&zones, now_serial().map_err(CommitError::Rejected)?)
            .map_err(CommitError::Rejected)?;
        let mut texts = Vec::new();
        for zone in &zones {
            let text = next.render_zone(zone).map_err(CommitError::Rejected)?;
            texts.push((zone_path(next.paths(), zone), text));
        }
        if persist {
            state::save(&self.registry.paths().state_file, next.to_file())
                .await
                .map_err(CommitError::Rejected)?;
        }
        for (path, text) in texts {
            run_blocking("write zone file", move || {
                write_atomic(&path, text.as_bytes(), 0o644)
            })
            .await
            .map_err(CommitError::ZoneWrite)?;
        }
        self.registry = next;
        Ok(())
    }

    fn finish<T>(
        &self,
        result: Result<(), CommitError>,
        reply: Reply<T>,
        value: T,
    ) -> Result<(), RegistryError> {
        match result {
            Ok(()) => {
                let _ = reply.send(Ok(value));
                Ok(())
            }
            Err(CommitError::Rejected(err)) => {
                let _ = reply.send(Err(err));
                Ok(())
            }
            Err(CommitError::ZoneWrite(err)) => {
                let _ = reply.send(Err(RegistryError::Stopped));
                Err(err)
            }
        }
    }
}
