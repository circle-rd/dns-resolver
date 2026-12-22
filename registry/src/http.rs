use std::collections::BTreeSet;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, PoisonError};

use axum::Router;
use axum::body::Bytes;
use axum::extract::{ConnectInfo, Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use serde::{Deserialize, Serialize};

use crate::acme_dns::{AcmeDnsClient, UpdateBody};
use crate::actor::RegistryHandle;
use crate::error::{RegistryError, invalid};
use crate::registry::Account;
use crate::types::{Fqdn, SourceIp, TxtValue};

#[derive(Clone)]
pub struct AppState {
    pub handle: RegistryHandle,
    pub acme: AcmeDnsClient,
    pub provisioning: Provisioning,
}

/// Hosts whose acme-dns account is being registered. A second first request for the same host
/// is refused while the first one is in flight, so no orphan account is created upstream.
/// The lock is held only to insert or remove a name, never across an await.
#[derive(Clone, Default)]
pub struct Provisioning {
    hosts: Arc<Mutex<BTreeSet<Fqdn>>>,
}

pub struct Claim {
    hosts: Arc<Mutex<BTreeSet<Fqdn>>>,
    host: Fqdn,
}

impl Provisioning {
    fn claim(&self, host: &Fqdn) -> Result<Claim, RegistryError> {
        let mut hosts = self.hosts.lock().unwrap_or_else(PoisonError::into_inner);
        if !hosts.insert(host.clone()) {
            return Err(RegistryError::Upstream {
                service: "acme-dns",
                detail: "registration already in progress".to_owned(),
            });
        }
        Ok(Claim {
            hosts: self.hosts.clone(),
            host: host.clone(),
        })
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        let mut hosts = self.hosts.lock().unwrap_or_else(PoisonError::into_inner);
        hosts.remove(&self.host);
    }
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/acme/{fqdn}", get(storage))
        .route("/update", post(update))
        .route("/healthz", get(healthz))
        .with_state(state)
}

impl IntoResponse for RegistryError {
    fn into_response(self) -> Response {
        let status = match &self {
            Self::Forbidden { .. } => StatusCode::FORBIDDEN,
            Self::Invalid { .. } | Self::Unsupported { .. } => StatusCode::BAD_REQUEST,
            Self::Upstream { .. } => StatusCode::SERVICE_UNAVAILABLE,
            Self::Config(_) | Self::Io { .. } | Self::State(_) | Self::Stopped => {
                StatusCode::INTERNAL_SERVER_ERROR
            }
        };
        if status == StatusCode::INTERNAL_SERVER_ERROR {
            tracing::error!(error = %self, "request failed");
        } else {
            tracing::warn!(error = %self, status = status.as_u16(), "request refused");
        }
        let reason = status.canonical_reason().unwrap_or("error");
        (status, reason).into_response()
    }
}

#[derive(Serialize)]
struct StorageView<'a> {
    username: &'a str,
    password: &'a str,
    fulldomain: &'a str,
    subdomain: &'a str,
    allowfrom: [&'static str; 0],
}

fn json_response<T: Serialize>(body: &T) -> Result<Response, RegistryError> {
    let bytes =
        serde_json::to_vec(body).map_err(|e| RegistryError::State(format!("encode: {e}")))?;
    Ok(([(header::CONTENT_TYPE, "application/json")], bytes).into_response())
}

/// lego HTTP storage GET. Never answers 404: an unknown host gets a 403 so lego does not register
/// on acme-dns by itself. Missing accounts are provisioned here, then returned.
async fn storage(
    State(app): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(raw): Path<String>,
) -> Result<Response, RegistryError> {
    let ip = SourceIp::from_peer(peer)?;
    if raw.starts_with("*.") {
        return Err(RegistryError::Unsupported {
            reason: "wildcard certificates are not supported",
        });
    }
    let host = Fqdn::parse(&raw)?;
    host.ensure_challenge_room()?;
    let account = match app.handle.lookup(ip, host.clone()).await? {
        Some(account) => account,
        None => provision(&app, ip, host).await?,
    };
    json_response(&StorageView {
        username: &account.username,
        password: account.password(),
        fulldomain: account.fulldomain.as_str(),
        subdomain: &account.subdomain,
        allowfrom: [],
    })
}

/// Registers the host on acme-dns unless a concurrent request did so first: the account is
/// looked up again once the claim is held.
async fn provision(
    app: &AppState,
    ip: SourceIp,
    host: Fqdn,
) -> Result<Arc<Account>, RegistryError> {
    let _claim = app.provisioning.claim(&host)?;
    if let Some(account) = app.handle.lookup(ip, host.clone()).await? {
        return Ok(account);
    }
    let registered = app.acme.register().await?;
    app.handle.register(ip, host, registered).await
}

#[derive(Deserialize)]
struct UpdateRequest {
    subdomain: String,
    txt: String,
}

/// Proxy for acme-dns `POST /update`. The registry checks the account, the subdomain, the source
/// zone and the stored secret, then re-encodes the validated body before forwarding it.
async fn update(
    State(app): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, RegistryError> {
    let ip = SourceIp::from_peer(peer)?;
    let username = credential_header(&headers, "x-api-user")?;
    let api_key = credential_header(&headers, "x-api-key")?;
    let account = app.handle.owner(ip, username.to_owned()).await?;
    if !same_secret(api_key, account.password()) {
        return Err(RegistryError::Forbidden {
            reason: "credentials rejected",
        });
    }
    let request: UpdateRequest =
        serde_json::from_slice(&body).map_err(|_| invalid("update body", "malformed JSON"))?;
    if request.subdomain != account.subdomain {
        return Err(RegistryError::Forbidden {
            reason: "subdomain mismatch",
        });
    }
    let txt = TxtValue::parse(&request.txt)?;
    let (status, reply) = app
        .acme
        .update(
            &account.username,
            api_key,
            &UpdateBody {
                subdomain: &account.subdomain,
                txt: txt.as_str(),
            },
        )
        .await?;
    match status.as_u16() {
        200..=299 => Ok(([(header::CONTENT_TYPE, "application/json")], reply).into_response()),
        401 | 403 => Err(RegistryError::Forbidden {
            reason: "acme-dns rejected credentials",
        }),
        400..=499 => Err(invalid("update", format!("acme-dns returned {status}"))),
        _ => Err(RegistryError::Upstream {
            service: "acme-dns",
            detail: format!("HTTP {status}"),
        }),
    }
}

fn credential_header<'a>(
    headers: &'a HeaderMap,
    name: &'static str,
) -> Result<&'a str, RegistryError> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .filter(|value| !value.is_empty())
        .ok_or(RegistryError::Forbidden {
            reason: "missing credentials",
        })
}

fn same_secret(presented: &str, stored: &str) -> bool {
    let a = presented.as_bytes();
    let b = stored.as_bytes();
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[derive(Serialize)]
struct HealthView {
    status: &'static str,
    endpoints: Vec<EndpointView>,
}

#[derive(Serialize)]
struct EndpointView {
    zone: String,
    endpoint: String,
    state: &'static str,
    failures: u32,
    hosts: usize,
    last_success_unix: Option<u64>,
}

async fn healthz(State(app): State<AppState>) -> Result<Response, RegistryError> {
    let endpoints = app
        .handle
        .health()
        .await?
        .into_iter()
        .map(|h| EndpointView {
            zone: h.zone.to_string(),
            endpoint: h.endpoint.to_string(),
            state: h.state,
            failures: h.failures,
            hosts: h.hosts,
            last_success_unix: h.last_success,
        })
        .collect();
    json_response(&HealthView {
        status: "ok",
        endpoints,
    })
}
