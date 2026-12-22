# Changelog

All notable changes to this project are documented in this file.

## v0.3.1 — 2026-12-22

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
- Image platforms: `linux/arm/v7` is no longer published; the image supports `linux/amd64` and `linux/arm64`. The pinned Rust builder image has no `linux/arm/v7` variant.
- Multi-stage Dockerfile: the registry is built from `registry/Cargo.lock` with `--locked`.
- Entrypoint: `dns-registry init` writes the `DOMAINS` zone files before CoreDNS starts; `dns-registry serve` runs with CoreDNS and docker-gen; SIGTERM/SIGINT are forwarded to all three.
- Compose: container healthcheck on `/healthz`; `dns_state` volume.
- The acme-dns API is internal only. Its ports are no longer published.
- acme-dns is attached to `acme-net`, an internal network shared only with the resolver, not to `dns-net`. Traefik cannot reach it.
- Documentation: the lego variables are `ACME_DNS_API_BASE` and `ACME_DNS_STORAGE_BASE_URL` (or `ACME_DNS_STORAGE_PATH`). The `ACMEDNS_*` names in previous docs were not read by lego and are removed.

### Fixed

- Documentation examples for Traefik ACME DNS-01 now use the variable names read by lego.
- acme-dns configuration: `database.engine` is `sqlite` (the image rejected `sqlite3`, so the ACME path never started). The unused `autoregister` key is removed.
- Container names: the hosts file entries are now `<name>.<DOMAIN>`. The previous bare names never matched a query, because the hosts plugin matches fully qualified names only. A bare name is still not resolved; use the qualified name.
- Entrypoint: the first of CoreDNS, docker-gen or the registry to exit stops the container with its exit status. SIGTERM and SIGINT stop all three and exit `0`.
- The `DOMAIN` zone file is written atomically (temporary file, sync, rename).
- Atomic writes never use the target path as the temporary name: even zone files ending in `.tmp` are written via a hidden sibling (`.<name>.tmp`), synced, and renamed over the target.
- Registry startup persists the bumped zone serials before writing zone files, so a restart never reuses a serial.
- Concurrent first requests for the same host register one acme-dns account. A second request while the first registration is in flight gets `503`.
- An acme-dns response with an empty password or an invalid `fulldomain` is refused with `503`.
- Account passwords are redacted in `Debug` output of the state file records.
- A removed endpoint keeps a stable state on each failed poll: the state file is no longer rewritten at every poll.
- A Traefik router for the nameserver name `ns.<zone>` is ignored, so the nameserver keeps a single A record.
- Zones that overlap `DOMAIN` (equal, parent or child) are refused at startup. Zone names above 242 characters are refused, so the derived SOA and NS names stay within the DNS limit.
- Hosts whose `_acme-challenge.` owner name would exceed 253 characters are refused with `400`.
- Traefik rules: tabs and newlines between tokens are accepted, a `Host(` text inside a quoted value is not read as a matcher, and escaped quotes inside double-quoted values are tracked.
- Registry arguments are validated before the environment is read.
- The poll task stops cleanly when SIGTERM arrives during a request to the actor.

### Known limitations

- The registry listens on plain HTTP on `REGISTRY_PORT`. Account credentials and TXT updates cross the LAN in clear text. Restrict the port to the Traefik hosts. TLS is a follow-up.
- Zone membership is decided by the source IP of the request. Two devices with the same IP on a LAN are indistinguishable.
- The endpoint IP is the address published in the zone. Traefik entrypoints must listen on that IP.
- Certificates for `DOMAINS` zones need `ACME_DNS_ENABLED=true`, so that the CA resolves `auth.DOMAIN`.
- Certificates for the `DOMAIN` zone itself cannot be issued through the registry: it serves `DOMAINS` zones only, and acme-dns is no longer reachable from Traefik. Keep such certificates on a previous release until the registry serves the local zone.
- The registry's `last_success_unix` is in memory. It is empty in `/healthz` after a restart until the first successful poll.
- Wildcard certificates (`*.zone`) are refused with `400`.
- IPv4 only.

### Governance

- `AGENTS.md` added, built from the CIRCLE Offensive Programming manifest v1.0. It records the exceptions E1 (polling instead of events) and E2 (grace period before removing an unreachable endpoint's A records).

## Migration

### Existing installs

Hosts on 32-bit ARM (`linux/arm/v7`, Raspberry Pi 2/3 with a 32-bit OS) stay on the previous release: the image now targets `linux/amd64` and `linux/arm64` only.

Installs without ACME DNS-01 keep their environment values. With `DOMAINS` empty the registry runs and publishes nothing. Upgrading the image changes the pinned CoreDNS and docker-gen versions: validate the Corefile and hosts template after upgrade.

Installs that issue certificates through ACME DNS-01 must change their compose file and environment:

1. Add the `dns_state` volume to the `dns` service. It holds the ACME accounts, the endpoint states and the zone serials. Without it, accounts are lost when the container is recreated.
2. Publish port `${REGISTRY_PORT:-8081}` on `HOST_IP` for the `dns` service (`"${HOST_IP}:${REGISTRY_PORT:-8081}:${REGISTRY_PORT:-8081}/tcp"`), and open it only to the Traefik hosts.
3. Rename the legacy `ACMEDNS_*` variables to `ACME_DNS_API_BASE` and `ACME_DNS_STORAGE_BASE_URL` (see the ACME guide). Lego ignored the old names.
4. Attach `acme-dns` to `acme-net` only, and attach the `dns` service to `acme-net` as well (see the compose example). `acme-dns` must not share a network with Traefik.
5. Certificates of the `DOMAIN` zone are not covered by this migration (see the known limitations). Plan them before changing their Traefik configuration.

### Adding a zone

1. Add the zone to `DOMAINS` on the resolver, for example `DOMAINS="a.com=192.168.1.10"`.
2. Ensure `DOMAIN` is not listed in `DOMAINS`. The local zone stays `DOMAIN`.
3. On each Traefik instance of the zone, add the API entrypoint, the `api@internal` router with the `ipAllowList` (`sourceRange` = resolver IP), and the ACME environment (`ACME_DNS_API_BASE`, `ACME_DNS_STORAGE_BASE_URL`).
4. Restart the resolver.
5. The CA must resolve `auth.<DOMAIN>`, the CNAME target used by DNS-01.
