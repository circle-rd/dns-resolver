use std::time::Duration;

use tokio::sync::watch;
use tokio::time::MissedTickBehavior;

use crate::actor::RegistryHandle;
use crate::endpoint::PollOutcome;
use crate::error::RegistryError;
use crate::traefik::{TraefikClient, report_hosts};
use crate::types::{Endpoint, ZoneName};

/// Polls one Traefik endpoint at a fixed interval (exception E1) until shutdown.
pub async fn run_endpoint(
    handle: RegistryHandle,
    client: TraefikClient,
    zone: ZoneName,
    endpoint: Endpoint,
    interval: Duration,
    mut shutdown: watch::Receiver<bool>,
) -> Result<(), RegistryError> {
    let mut ticker = tokio::time::interval(interval);
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            biased;
            _ = shutdown.changed() => return Ok(()),
            _ = ticker.tick() => {}
        }
        let outcome = tokio::select! {
            biased;
            _ = shutdown.changed() => return Ok(()),
            routers = client.routers(endpoint) => match routers {
                Ok(routers) => PollOutcome::Reported(report_hosts(endpoint, &zone, &routers)),
                Err(err) => PollOutcome::Failed(err.to_string()),
            },
        };
        let accepted = tokio::select! {
            biased;
            _ = shutdown.changed() => return Ok(()),
            result = handle.poll(endpoint, outcome) => result,
        };
        match accepted {
            Ok(()) => {}
            Err(RegistryError::Stopped) if *shutdown.borrow() => return Ok(()),
            Err(err) => return Err(err),
        }
    }
}
