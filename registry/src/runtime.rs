use std::net::SocketAddr;
use std::sync::Arc;

use tokio::signal::unix::SignalKind;
use tokio::sync::watch;
use tokio::task::JoinSet;

use crate::acme_dns::AcmeDnsClient;
use crate::actor::{self, bootstrap};
use crate::config::Config;
use crate::error::RegistryError;
use crate::http::{self, AppState};
use crate::poll;
use crate::traefik::TraefikClient;

pub async fn init(config: Arc<Config>) -> Result<(), RegistryError> {
    bootstrap(config).await.map(|_| ())
}

type Task = Result<(), RegistryError>;

/// Runs the actor, one poll task per endpoint and the HTTP server under one supervisor.
/// Any task ending stops the whole service; SIGTERM and SIGINT request a graceful stop.
pub async fn serve(config: Arc<Config>) -> Result<(), RegistryError> {
    let registry = bootstrap(config.clone()).await?;
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let (handle, actor_task) = actor::spawn(registry, shutdown_rx.clone());
    let traefik = TraefikClient::new()?;
    let acme = AcmeDnsClient::new(&config.acme_dns_upstream)?;

    let mut tasks: JoinSet<Task> = JoinSet::new();
    tasks.spawn(actor_task);
    for zone in &config.zones {
        for endpoint in &zone.endpoints {
            tasks.spawn(poll::run_endpoint(
                handle.clone(),
                traefik.clone(),
                zone.zone.clone(),
                *endpoint,
                config.poll_interval,
                shutdown_rx.clone(),
            ));
        }
    }

    let listener = tokio::net::TcpListener::bind(("0.0.0.0", config.registry_port))
        .await
        .map_err(|source| RegistryError::Io {
            what: "bind registry port",
            source,
        })?;
    tracing::info!(
        port = config.registry_port,
        zones = config.zones.len(),
        "registry listening"
    );
    let app = http::router(AppState {
        handle: handle.clone(),
        acme,
        provisioning: http::Provisioning::default(),
    });
    let mut http_shutdown = shutdown_rx.clone();
    tasks.spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(async move {
            let _ = http_shutdown.changed().await;
        })
        .await
        .map_err(|source| RegistryError::Io {
            what: "http server",
            source,
        })
    });
    drop(handle);
    drop(shutdown_rx);

    let first = tokio::select! {
        signal = wait_for_signal() => signal,
        joined = tasks.join_next() => flatten(joined),
    };
    shutdown_tx.send_replace(true);
    let mut outcome = first;
    while let Some(joined) = tasks.join_next().await {
        let result = flatten(Some(joined));
        if outcome.is_ok() {
            outcome = result;
        }
    }
    outcome
}

fn flatten(joined: Option<Result<Task, tokio::task::JoinError>>) -> Task {
    match joined {
        None => Ok(()),
        Some(Ok(result)) => result,
        Some(Err(join)) => Err(RegistryError::Io {
            what: "task join",
            source: std::io::Error::other(join),
        }),
    }
}

async fn wait_for_signal() -> Task {
    let mut terminate = tokio::signal::unix::signal(SignalKind::terminate()).map_err(|source| {
        RegistryError::Io {
            what: "install SIGTERM handler",
            source,
        }
    })?;
    tokio::select! {
        result = tokio::signal::ctrl_c() => result.map_err(|source| RegistryError::Io {
            what: "install SIGINT handler",
            source,
        }),
        _ = terminate.recv() => Ok(()),
    }
}
