#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use registry::config::{Config, parse_domains, parse_poll};
use registry::types::ZoneName;

fn domain() -> ZoneName {
    ZoneName::parse("lab.lan").expect("zone")
}

#[test]
fn valid_grammar_with_ports_and_multiple_zones() {
    let zones =
        parse_domains("a.com=10.0.0.5,10.0.0.6:9000;b.org=10.0.1.5", &domain()).expect("valid");
    assert_eq!(zones.len(), 2);
    assert_eq!(zones[0].endpoints.len(), 2);
    assert_eq!(zones[0].endpoints[0].to_string(), "10.0.0.5:8080");
    assert_eq!(zones[0].endpoints[1].to_string(), "10.0.0.6:9000");
    assert_eq!(zones[1].zone.as_str(), "b.org");
}

#[test]
fn zone_overlapping_domain_by_parent_is_refused() {
    let local = ZoneName::parse("home.lab.lan").expect("zone");
    assert!(parse_domains("lab.lan=10.0.0.5", &local).is_err());
    assert!(parse_domains("a.home.lab.lan=10.0.0.5", &local).is_err());
    assert!(parse_domains("other.lan=10.0.0.5", &local).is_ok());
}

#[test]
fn empty_domains_means_no_zones() {
    assert!(parse_domains("  ", &domain()).expect("empty").is_empty());
}

#[test]
fn invalid_domains_are_refused() {
    let cases = [
        "a.com",
        "a.com=",
        "a.com=10.0.0.5;",
        "a.com=10.0.0.5:0",
        "a.com=10.0.0.5:70000",
        "a.com=10.0.0.5,10.0.0.5",
        "a.com=10.0.0.5;b.com=10.0.0.5",
        "a.com=10.0.0.5;a.com=10.0.0.6",
        "a.com=10.0.0.5;sub.a.com=10.0.0.6",
        "lab.lan=10.0.0.5",
        "lan=10.0.0.5",
        "a.com=not-an-ip",
        "a.com=2001:db8::1",
        "a.lab.lan=10.0.0.5",
    ];
    for case in cases {
        assert!(parse_domains(case, &domain()).is_err(), "accepted: {case}");
    }
}

#[test]
fn poll_grammar() {
    assert_eq!(parse_poll("10s").expect("ok").as_secs(), 10);
    assert_eq!(parse_poll("2m").expect("ok").as_secs(), 120);
    for bad in ["0s", "500ms", "", "2h", "10", "99999999999999999999s"] {
        assert!(parse_poll(bad).is_err(), "accepted: {bad}");
    }
}

#[test]
fn startup_requires_domain_and_http_upstream() {
    let base = |k: &str| match k {
        "DOMAIN" => Some("lab.lan".to_owned()),
        "HOST_IP" => Some("10.9.8.7".to_owned()),
        _ => None,
    };
    assert!(Config::from_lookup(base).is_ok());
    assert!(Config::from_lookup(|_| None).is_err());
    let bad_upstream = |k: &str| match k {
        "ACME_DNS_UPSTREAM" => Some("https://acme-dns:443".to_owned()),
        other => base(other),
    };
    assert!(Config::from_lookup(bad_upstream).is_err());
}
