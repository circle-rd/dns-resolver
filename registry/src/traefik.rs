use std::collections::BTreeSet;
use std::time::Duration;

use serde::Deserialize;

use crate::error::RegistryError;
use crate::types::{Endpoint, Fqdn, ZoneName};

pub const POLL_TIMEOUT: Duration = Duration::from_secs(5);

/// Router as reported by `GET /api/http/routers`. Required fields: `name`, `rule`, `status`.
/// Every other field (service, entryPoints, provider, middlewares, ...) is ignored.
#[derive(Debug, Deserialize)]
pub struct RouterDto {
    pub name: String,
    pub rule: String,
    pub status: String,
}

#[derive(Clone)]
pub struct TraefikClient {
    http: reqwest::Client,
}

impl TraefikClient {
    pub fn new() -> Result<Self, RegistryError> {
        let http = reqwest::Client::builder()
            .timeout(POLL_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .build()
            .map_err(|e| RegistryError::Upstream {
                service: "traefik",
                detail: e.to_string(),
            })?;
        Ok(Self { http })
    }

    pub async fn routers(&self, endpoint: Endpoint) -> Result<Vec<RouterDto>, RegistryError> {
        let upstream = |detail: String| RegistryError::Upstream {
            service: "traefik",
            detail,
        };
        let url = format!("http://{endpoint}/api/http/routers");
        let response = self
            .http
            .get(url)
            .send()
            .await
            .map_err(|e| upstream(e.to_string()))?;
        let status = response.status();
        if !status.is_success() {
            return Err(upstream(format!("HTTP {status}")));
        }
        response
            .json::<Vec<RouterDto>>()
            .await
            .map_err(|e| upstream(format!("invalid router list: {e}")))
    }
}

/// Hosts an endpoint reports for its zone. Hosts outside the zone are dropped with a WARN.
pub fn report_hosts(endpoint: Endpoint, zone: &ZoneName, routers: &[RouterDto]) -> BTreeSet<Fqdn> {
    let mut accepted = BTreeSet::new();
    for router in routers {
        if router.status != "enabled" {
            tracing::debug!(%endpoint, router = %router.name, status = %router.status, "router not enabled, skipped");
            continue;
        }
        let arguments = match crate::rule::host_arguments(&router.rule) {
            Ok(arguments) => arguments,
            Err(err) => {
                tracing::warn!(%endpoint, router = %router.name, error = %err, "router rule not parsed, skipped");
                continue;
            }
        };
        for raw in arguments {
            match Fqdn::parse(&raw) {
                Ok(host) if host == zone.nameserver() => {
                    tracing::warn!(%endpoint, zone = %zone, "reserved nameserver host ignored");
                }
                Ok(host) if zone.covers(&host) => {
                    accepted.insert(host);
                }
                Ok(host) => {
                    tracing::warn!(%endpoint, zone = %zone, host = %host, "host outside zone ignored");
                }
                Err(err) => {
                    tracing::warn!(%endpoint, router = %router.name, error = %err, "invalid host ignored");
                }
            }
        }
    }
    accepted
}
