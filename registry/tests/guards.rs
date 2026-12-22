#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::net::SocketAddr;
use std::sync::Arc;

use registry::acme_dns::RegisteredAccount;
use registry::config::{Config, DEFAULT_REGISTRY_PORT};
use registry::endpoint::PollOutcome;
use registry::error::RegistryError;
use registry::registry::Registry;
use registry::state::StateFile;
use registry::traefik::{RouterDto, report_hosts};
use registry::types::{Endpoint, Fqdn, SourceIp, ZoneName};
use secrecy::SecretString;

fn config() -> Arc<Config> {
    let config = Config::from_lookup(|key| {
        match key {
            "DOMAIN" => Some("lab.lan"),
            "HOST_IP" => Some("10.9.8.7"),
            "DOMAINS" => Some("a.com=10.0.0.5;b.org=10.0.1.5:8080"),
            _ => None,
        }
        .map(str::to_owned)
    })
    .expect("config");
    assert_eq!(config.registry_port, DEFAULT_REGISTRY_PORT);
    Arc::new(config)
}

fn source(ip: &str) -> SourceIp {
    let peer: SocketAddr = format!("{ip}:4000").parse().expect("addr");
    SourceIp::from_peer(peer).expect("ipv4")
}

fn fqdn(raw: &str) -> Fqdn {
    Fqdn::parse(raw).expect("fqdn")
}

fn publish(registry: &mut Registry, endpoint: &str, hosts: &[&str]) {
    let endpoint = Endpoint::parse(endpoint).expect("endpoint");
    let hosts = hosts.iter().map(|h| fqdn(h)).collect();
    registry
        .apply_poll(endpoint, PollOutcome::Reported(hosts), 1)
        .expect("poll");
}

fn router(rule: &str, status: &str) -> RouterDto {
    RouterDto {
        name: "r@docker".to_owned(),
        rule: rule.to_owned(),
        status: status.to_owned(),
    }
}

#[test]
fn unknown_source_is_refused() {
    let mut registry = Registry::restore(config(), StateFile::default()).expect("restore");
    publish(&mut registry, "10.0.0.5:8080", &["svc.a.com"]);
    let err = registry
        .authorize(source("10.0.0.99"), &fqdn("svc.a.com"))
        .expect_err("unknown source");
    assert!(matches!(err, RegistryError::Forbidden { .. }));
}

#[test]
fn unpublished_host_is_refused() {
    let mut registry = Registry::restore(config(), StateFile::default()).expect("restore");
    publish(&mut registry, "10.0.0.5:8080", &["svc.a.com"]);
    assert!(
        registry
            .authorize(source("10.0.0.5"), &fqdn("other.a.com"))
            .is_err()
    );
    assert!(
        registry
            .authorize(source("10.0.0.5"), &fqdn("svc.a.com"))
            .is_ok()
    );
}

#[test]
fn foreign_zone_endpoint_cannot_claim_host() {
    let mut registry = Registry::restore(config(), StateFile::default()).expect("restore");
    publish(&mut registry, "10.0.1.5:8080", &["svc.b.org"]);
    publish(&mut registry, "10.0.0.5:8080", &["svc.a.com"]);
    assert!(
        registry
            .authorize(source("10.0.1.5"), &fqdn("svc.a.com"))
            .is_err()
    );
    assert!(
        registry
            .authorize(source("10.0.1.5"), &fqdn("svc.b.org"))
            .is_ok()
    );
}

#[test]
fn removed_endpoint_withdraws_its_hosts() {
    let mut registry = Registry::restore(config(), StateFile::default()).expect("restore");
    publish(&mut registry, "10.0.0.5:8080", &["svc.a.com"]);
    let endpoint = Endpoint::parse("10.0.0.5:8080").expect("endpoint");
    for _ in 0..3 {
        registry
            .apply_poll(endpoint, PollOutcome::Failed("down".to_owned()), 2)
            .expect("poll");
    }
    assert!(
        registry
            .authorize(source("10.0.0.5"), &fqdn("svc.a.com"))
            .is_err()
    );
}

#[test]
fn host_outside_zone_reported_by_endpoint_is_ignored() {
    let zone = ZoneName::parse("a.com").expect("zone");
    let endpoint = Endpoint::parse("10.0.0.5:8080").expect("endpoint");
    let hosts = report_hosts(
        endpoint,
        &zone,
        &[router("Host(`evil.b.org`) || Host(`svc.a.com`)", "enabled")],
    );
    assert_eq!(
        hosts.into_iter().map(|h| h.to_string()).collect::<Vec<_>>(),
        vec!["svc.a.com"]
    );
}

#[test]
fn disabled_router_is_not_published() {
    let zone = ZoneName::parse("a.com").expect("zone");
    let endpoint = Endpoint::parse("10.0.0.5:8080").expect("endpoint");
    let hosts = report_hosts(endpoint, &zone, &[router("Host(`svc.a.com`)", "disabled")]);
    assert!(hosts.is_empty());
}

#[test]
fn account_is_not_created_for_unpublished_host() {
    let mut registry = Registry::restore(config(), StateFile::default()).expect("restore");
    let registered = RegisteredAccount {
        username: "user".to_owned(),
        password: SecretString::from("secret".to_owned()),
        subdomain: "sub".to_owned(),
        fulldomain: fqdn("sub.auth.lab.lan"),
    };
    let err = registry
        .register(source("10.0.0.5"), &fqdn("svc.a.com"), registered)
        .err()
        .expect("refused");
    assert!(matches!(err, RegistryError::Forbidden { .. }));
    assert!(
        registry
            .lookup(source("10.0.0.5"), &fqdn("svc.a.com"))
            .is_err()
    );
    assert!(registry.to_file().accounts.is_empty());
}

#[test]
fn reserved_nameserver_host_is_not_published() {
    let zone = ZoneName::parse("a.com").expect("zone");
    let endpoint = Endpoint::parse("10.0.0.5:8080").expect("endpoint");
    let hosts = report_hosts(
        endpoint,
        &zone,
        &[router("Host(`ns.a.com`) || Host(`svc.a.com`)", "enabled")],
    );
    assert_eq!(
        hosts.into_iter().map(|h| h.to_string()).collect::<Vec<_>>(),
        vec!["svc.a.com"]
    );
}
