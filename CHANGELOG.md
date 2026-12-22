# Changelog

All notable changes to this project are documented in this file.

## Unreleased

### Added

- Multi-domain support: `DOMAINS` serves several authoritative zones from one instance. Syntax: `DOMAINS="a.com=192.168.1.10,192.168.10.13:8080;b.org=192.168.1.15"`. `;` separates zones, `=` separates a zone from its Traefik endpoints, `,` separates endpoints, `:port` is optional (default `8080`). IPv4 only.
- Rust registry (`registry/`) running in the dns-resolver container next to CoreDNS. It polls the Traefik API (`GET /api/http/routers`) of each endpoint, publishes the hosts reported by each endpoint as A records (multi-A when several endpoints report the same host), and writes one zone file per zone.
- DNS-01 through acme-dns for every zone, without manual CNAME creation. The registry is the only gate in front of acme-dns; acme-dns is no longer published.
- Registry HTTP port `8081` (`REGISTRY_PORT`), bound to `${HOST_IP}`: lego storage (`/acme/{fqdn}`), TXT update proxy (`/update`), health (`/healthz`).
- Environment variables: `DOMAINS`, `TRAEFIK_POLL` (default `10s`), `TRAEFIK_MAX_FAILURES` (default `3`), `REGISTRY_PORT` (default `8081`), `ACME_DNS_UPSTREAM` (default `http://acme-dns:80`).
- Persistent registry state in the `dns_state` volume (`/var/lib/dns-resolver`): ACME accounts, endpoint states, zone serials.
- Container healthcheck on `/healthz`.

### Changed

- CoreDNS `1.12.0` → `1.15.0`.
- docker-gen `latest` → `0.18.0`.
- acme-dns `latest` → `v2.0.2`.
- Base image Alpine `3.21` → `3.24.4` (3.21 reached end of support).
- Multi-stage Dockerfile: the registry is built from `registry/Cargo.lock` with `--locked`.
- Entrypoint: `dns-registry init` writes the `DOMAINS` zone files before CoreDNS starts; `dns-registry serve` runs with CoreDNS and docker-gen; SIGTERM/SIGINT are forwarded to all three.
- Compose: container healthcheck on `/healthz`; `dns_state` volume.
- The acme-dns API is internal only. Its ports are no longer published.
- Documentation: the lego variables are `ACME_DNS_API_BASE` and `ACME_DNS_STORAGE_BASE_URL` (or `ACME_DNS_STORAGE_PATH`). The `ACMEDNS_*` names in previous docs were not read by lego and are removed.

### Fixed

- Documentation examples for Traefik ACME DNS-01 now use the variable names read by lego.
- acme-dns configuration: `database.engine` is `sqlite` (the image rejected `sqlite3`, so the ACME path never started). The unused `autoregister` key is removed.
- Container names: the hosts file entries are now `<name>.<DOMAIN>`. The previous bare names never matched a query, because the hosts plugin matches fully qualified names only. A bare name is still not resolved; use the qualified name.

### Known limitations

- The registry listens on plain HTTP on `REGISTRY_PORT`. Account credentials and TXT updates cross the LAN in clear text. Restrict the port to the Traefik hosts. TLS is a follow-up.
- Zone membership is decided by the source IP of the request. Two devices with the same IP on a LAN are indistinguishable.
- The endpoint IP is the address published in the zone. Traefik entrypoints must listen on that IP.
- Certificates for `DOMAINS` zones need `ACME_DNS_ENABLED=true`, so that the CA resolves `auth.DOMAIN`.
- Wildcard certificates (`*.zone`) are refused with `400`.
- IPv4 only.

### Governance

- `AGENTS.md` added, built from the CIRCLE Offensive Programming manifest v1.0. It records the exceptions E1 (polling instead of events) and E2 (grace period before removing an unreachable endpoint's A records).

## Migration

### Existing installs

No configuration change is required. `DOMAIN`, `HOST_IP`, `ACME_DNS_ENABLED`, `DNS_UPSTREAM`, `DNS_AUTHORITATIVE` and the existing Traefik ACME settings keep working. With `DOMAINS` empty the registry runs and publishes nothing.

Upgrading the image changes the pinned CoreDNS and docker-gen versions. Validate the Corefile and hosts template after upgrade.

If your Traefik ACME configuration used the `ACMEDNS_*` variables, rename them to `ACME_DNS_API_BASE` and `ACME_DNS_STORAGE_BASE_URL` (see the ACME guide). Lego ignored the old names.

Port `8081` is now published on `HOST_IP`. Open it only to the Traefik VMs.

### Adding a zone

1. Add the zone to `DOMAINS` on the resolver, for example `DOMAINS="a.com=192.168.1.10"`.
2. Ensure `DOMAIN` is not listed in `DOMAINS`. The local zone stays `DOMAIN`.
3. On each Traefik instance of the zone, add the API entrypoint, the `api@internal` router with the `ipAllowList` (`sourceRange` = resolver IP), and the ACME environment (`ACME_DNS_API_BASE`, `ACME_DNS_STORAGE_BASE_URL`).
4. Restart the resolver.
5. The CA must resolve `auth.<DOMAIN>`, the CNAME target used by DNS-01.
