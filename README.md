# dns-resolver

[![Build & Publish](https://github.com/Circle-RD/dns-resolver/actions/workflows/docker-publish.yml/badge.svg)](https://github.com/Circle-RD/dns-resolver/actions/workflows/docker-publish.yml)
[![GitHub Container Registry](https://img.shields.io/badge/ghcr.io-circle--rd%2Fdns--resolver-blue?logo=docker)](https://github.com/Circle-RD/dns-resolver/pkgs/container/dns-resolver)
[![License: MIT](https://img.shields.io/badge/License-MIT-yellow.svg)](LICENSE)

Internal DNS resolver combining **CoreDNS**, **docker-gen** and a **zone registry** in a single container. Automatically populates DNS entries for every running container, resolves your domain zone to the host IP, and serves additional zones from the Traefik instances that host them. Ready to pair with Traefik for zero-config service routing.

Configured entirely via **environment variables**. No config file to maintain.

---

## Architecture

```mermaid
flowchart LR
    client["🖥️ Client"]

    subgraph container["dns-resolver container"]
        coredns["CoreDNS\n:53 UDP/TCP"]
        dockergen["docker-gen\n(background watcher)"]
        registry["dns-registry\n:8081 (poll, ACME storage)"]
    end

    traefik["Traefik\n(reverse proxy)"]
    traefikB["Traefik of zone b.org\n(API :8080)"]
    acmedns["acme-dns\n(internal)"]
    docker["🐋 Docker socket"]

    client -->|"DNS query\n*.home.example.com"| coredns
    coredns -->|"→ HOST_IP\n(wildcard zone)"| client
    coredns -->|"container-name\n→ container IP\n(hosts file)"| client
    docker -->|"container start/stop\nevents"| dockergen
    dockergen -->|"rewrites\n/etc/coredns/hosts"| coredns
    registry -->|"GET /api/http/routers"| traefik
    registry -->|"GET /api/http/routers"| traefikB
    registry -->|"zone files (a.com, b.org)"| coredns
    registry -->|"register, update"| acmedns
    client -->|"HTTPS\nHost: svc-a.home.example.com"| traefik
```

> docker-gen watches the Docker socket and rewrites `/etc/coredns/hosts` on every container event (`DOCKERGEN_WAIT` debounce, default 5 s–30 s). CoreDNS reloads the file at `HOSTS_RELOAD` interval (default 15 s), making new containers resolvable within seconds. The registry polls the Traefik endpoints of `DOMAINS` every `TRAEFIK_POLL` (default 10 s).

---

## Quick start

```bash
# Pull the image
docker pull ghcr.io/circle-rd/dns-resolver:latest

# Or build locally
git clone https://github.com/Circle-RD/dns-resolver.git
cd dns-resolver
docker build -t dns-resolver .
```

Create a `.env` from the template and adjust values:

```bash
cp .env.example .env
$EDITOR .env
docker compose up -d
```

---

## Environment variables

| Variable            | Required | Default   | Description                                                                                  |
| ------------------- | -------- | --------- | -------------------------------------------------------------------------------------------- |
| `DOMAIN`            | **Yes**  | —         | Internal domain zone (e.g. `home.example.com`)                                               |
| `HOST_IP`           | **Yes**  | —         | IP of the host; all `*.DOMAIN` queries resolve to this address                               |
| `DNS_UPSTREAM`      | No       | `1.1.1.1` | Upstream resolver for external queries                                                       |
| `DNS_AUTHORITATIVE` | No       | `true`    | `true` → NXDOMAIN for unknown names; `false` → forward unknowns to upstream                  |
| `ACME_DNS_ENABLED`  | No       | `false`   | Enable ACME DNS-01 support; adds a CoreDNS forward stanza for `auth.DOMAIN` (`true`/`false`) |
| `HOSTS_RELOAD`      | No       | `15s`     | CoreDNS reload interval for `/etc/coredns/hosts`                                             |
| `ZONE_RELOAD`       | No       | `30s`     | CoreDNS reload interval for the `DOMAIN` zone file                                           |
| `DOCKERGEN_WAIT`    | No       | `5s:30s`  | docker-gen debounce interval (default 5 s–30 s)                                              |
| `DOMAINS`           | No       | empty     | Extra zones and their Traefik API endpoints: `a.com=192.168.10.10,192.168.10.13:8080;b.org=192.168.20.10`. See [Multiple zones](#multiple-zones-domains). |
| `TRAEFIK_POLL`      | No       | `10s`     | Interval between two polls of each Traefik endpoint (`10s`, `2m`; `1s` to `1h`)              |
| `TRAEFIK_MAX_FAILURES` | No    | `3`       | Failed polls before an endpoint's records are removed (`1` to `100`)                         |
| `REGISTRY_PORT`     | No       | `8081`    | Registry HTTP port inside the container: ACME storage, TXT updates, `/healthz`. Publish on `HOST_IP`. |

> **Note:** `HOST_IP` is typically the IP of the host running the container, but can also be a local IP of a router or other device. The registry compares the source IP of the endpoints with the zone endpoints, so `HOST_IP` is not used for zone matching.

> **Production Tips:** On a docker infrastructure with few containers (stable), `DOCKERGEN_WAIT=5s:30s` + `HOSTS_RELOAD=15s` is recommended. On a very dynamic infrastructure with many containers (unstable), `DOCKERGEN_WAIT=1s:5s` + `HOSTS_RELOAD=5s` is recommended.

### Authoritative vs split-horizon

| `DNS_AUTHORITATIVE` | Unknown subdomain under `DOMAIN` | External query              |
| ------------------- | -------------------------------- | --------------------------- |
| `true` (default)    | `NXDOMAIN`                       | Forwarded to `DNS_UPSTREAM` |
| `false`             | Forwarded to `DNS_UPSTREAM`      | Forwarded to `DNS_UPSTREAM` |

Use `false` for split-horizon DNS — the zone is served locally, but unknown subdomains fall through to your upstream resolver.

---

## Multiple zones (DOMAINS)

`DOMAINS` serves zones other than `DOMAIN` from the same resolver. Each Traefik instance serves one zone. A zone can have several Traefik instances, and a host reported by several of them is published with several A records (high availability).

```ini
DOMAIN=lab.lan
DOMAINS="a.com=192.168.10.10,192.168.10.13:8080;b.org=192.168.20.10"
```

- `;` separates zones, `=` separates a zone from its Traefik endpoints, `,` separates endpoints. The port defaults to `8080`, the Traefik API entrypoint. IPv4 only.
- `DOMAIN` is the local zone and must not appear in `DOMAINS`.
- The registry polls `GET /api/http/routers` on each endpoint. A host is published at the endpoint IP that reports it, and only inside the zone of that endpoint.
- Names of a `DOMAINS` zone that no endpoint publishes return `NXDOMAIN`. There is no wildcard.
- An endpoint that stops answering keeps its records for `TRAEFIK_MAX_FAILURES` polls, then loses them. Its ACME accounts are kept.

Each Traefik instance needs an API entrypoint and an `api@internal` router restricted to the resolver. The full configuration is in the [Traefik guide](docs-site/content/docs/guides/1.traefik.md).

The startup refuses an invalid `DOMAINS`: duplicate or nested zones, a zone equal to `DOMAIN`, an endpoint without IP, an invalid or duplicate port, an IP used by two zones, or a zone without endpoint.

---

## ACME DNS-01 challenge

The registry issues the `_acme-challenge` CNAME for each certified host and forwards the TXT updates from Traefik to an internal **acme-dns** sidecar. Traefik only needs two variables, and they point at the registry, not at acme-dns. Accounts are created automatically: no manual CNAME is needed. The scope is the `DOMAINS` zones: certificates of the `DOMAIN` zone itself are not covered yet (see the CHANGELOG known limitations).

### How it works

```mermaid
sequenceDiagram
    participant T as Traefik (lego)
    participant R as Registry (dns-resolver)
    participant AD as acme-dns (internal)
    participant CA as Internal CA
    participant CD as CoreDNS (dns-resolver)

    T->>R: GET /acme/svc.a.com
    R->>AD: POST /register (first time only)
    R-->>T: account (CNAME published in the zone)
    CA->>CD: CNAME _acme-challenge.svc.a.com?
    CD-->>CA: CNAME <uuid>.auth.DOMAIN
    T->>R: POST /update (TXT)
    R->>AD: POST /update (checked, then forwarded)
    CA->>CD: TXT <uuid>.auth.DOMAIN?
    CD->>AD: forward auth.DOMAIN → acme-dns:53
    AD-->>CA: TXT <token>
```

The registry only answers storage requests for hosts that a Traefik endpoint of the zone currently publishes. It refuses `POST /update` requests whose account, subdomain, source zone or secret do not match.

### Setup

**1. Enable in `.env`:**

```env
ACME_DNS_ENABLED=true
```

This adds the `auth.DOMAIN` forward. The CA must resolve `auth.DOMAIN` through the resolver, because the challenge CNAMEs point there.

**2. Keep the `acme-dns` service in your compose** (see the example below). It is pinned to `joohoi/acme-dns:v2.0.2` and is internal only: nothing is published.

**3. Configure Traefik** (static configuration + environment variables):

```yaml
# traefik.yml — static configuration
certificatesResolvers:
  internal:
    acme:
      caServer: "https://ca.home.example.com/acme/acme/directory"
      storage: "/data/acme.json"
      dnsChallenge:
        provider: acmedns
        resolvers:
          - "<HOST_IP>:53"
```

```yaml
# In the Traefik service environment block:
environment:
  - ACME_DNS_API_BASE=http://<HOST_IP>:8081          # the registry, not acme-dns
  - ACME_DNS_STORAGE_BASE_URL=http://<HOST_IP>:8081/acme
```

> The `ACMEDNS_*` names in earlier versions were not read by lego. Use the `ACME_DNS_*` names above.

### Testing

```bash
# Account of a host published by its zone (403 for any other host or source)
curl -s http://<HOST_IP>:8081/acme/svc.a.com | jq .

# Challenge CNAME published in the zone
dig @<HOST_IP> _acme-challenge.svc.a.com CNAME +short

# Registry state, one entry per endpoint
curl -s http://<HOST_IP>:8081/healthz | jq .
```

Full guide: [ACME DNS-01 challenge](docs-site/content/docs/guides/2.acme-dns01.md).

---

## docker-compose example

> Requires Docker Compose CLI **v2.24+** for the inline `configs.content` interpolation.

```yaml
volumes:
  acme_dns_data:
  dns_state:

configs:
  acme_dns_config:
    content: |
      [general]
      listen = "0.0.0.0:53"
      protocol = "both"
      domain = "auth.${DOMAIN}"
      nsname = "acme-dns.${DOMAIN}"
      nsadmin = "hostmaster.${DOMAIN}"
      debug = false

      [database]
      engine = "sqlite"
      connection = "/var/lib/acme-dns/acme-dns.db"

      [api]
      ip = "0.0.0.0"
      port = "80"
      tls = "none"
      disable_registration = false
      use_header = false

      [logconfig]
      loglevel = "info"
      logtype = "stdout"
      logformat = "text"

networks:
  dns-net:
    name: dns-net
  # Private to the resolver and acme-dns. Internal: no route outside the host.
  acme-net:
    name: dns-acme-net
    internal: true

services:
  dns:
    image: ghcr.io/circle-rd/dns-resolver:latest
    container_name: dns
    restart: unless-stopped
    ports:
      - "${HOST_IP}:53:53/udp"
      - "${HOST_IP}:53:53/tcp"
      - "${HOST_IP}:8081:8081/tcp"
    environment:
      - DOMAIN=${DOMAIN}
      - HOST_IP=${HOST_IP}
      - DNS_UPSTREAM=${DNS_UPSTREAM:-1.1.1.1}
      - DNS_AUTHORITATIVE=${DNS_AUTHORITATIVE:-true}
      - ACME_DNS_ENABLED=${ACME_DNS_ENABLED:-false}
      - DOMAINS=${DOMAINS:-}
      - TRAEFIK_POLL=${TRAEFIK_POLL:-10s}
      - TRAEFIK_MAX_FAILURES=${TRAEFIK_MAX_FAILURES:-3}
      - HOSTS_RELOAD=${HOSTS_RELOAD:-15s}
      - ZONE_RELOAD=${ZONE_RELOAD:-30s}
      - DOCKERGEN_WAIT=${DOCKERGEN_WAIT:-5s:30s}
    volumes:
      - /var/run/docker.sock:/var/run/docker.sock:ro
      - dns_state:/var/lib/dns-resolver
    networks:
      - dns-net
      - acme-net

  # Internal only: no ports are published, and it is attached to acme-net alone (not reachable from Traefik).
  # Remove if ACME_DNS_ENABLED is not used.
  acme-dns:
    image: joohoi/acme-dns:v2.0.2
    container_name: acme-dns
    restart: unless-stopped
    configs:
      - source: acme_dns_config
        target: /etc/acme-dns/config.cfg
    volumes:
      - acme_dns_data:/var/lib/acme-dns
    networks:
      - acme-net
```

> Binding port 53 to `${HOST_IP}` instead of `0.0.0.0` avoids conflicts with `systemd-resolved` on Linux hosts.

---

## Testing

**Verify the wildcard zone resolves to HOST_IP:**

```bash
dig @<HOST_IP> anything.home.example.com +short
# → <HOST_IP>
```

**Verify container name resolution** (fully qualified, the local zone is appended):

```bash
# With a running container named "myapp":
dig @<HOST_IP> myapp.home.example.com +short
# → <container-IP>
```

A bare `myapp` is not resolved.

**Verify external resolution still works:**

```bash
dig @<HOST_IP> github.com +short
# → (public IP)
```

**Traefik integration — route a service:**

```yaml
# In the service container labels:
labels:
  - "traefik.enable=true"
  - "traefik.http.routers.myapp.rule=Host(`myapp.home.example.com`)"
```

Point your client's DNS to `HOST_IP`, then open `https://myapp.home.example.com`. Traefik receives the request via the wildcard zone and routes it by the `Host()` header.

**Registry tests (Rust crate):** from `registry/`, run `cargo fmt --all -- --check`, `cargo clippy --all-targets --locked -- -D warnings`, `cargo test --locked` and `cargo deny check`.

---

## Multi-arch support

The published image supports the following platforms:

| Platform       | Architecture                             |
| -------------- | ---------------------------------------- |
| `linux/amd64`  | x86-64 servers, VMs                      |
| `linux/arm64`  | ARM64 (Apple M\*, AWS Graviton, RPi 4/5) |
| `linux/arm/v7` | ARMv7 (Raspberry Pi 2/3)                 |

Docker will automatically pull the correct variant for your host.

---

## How it works

1. On startup, `entrypoint.sh` validates `DOMAIN` and `HOST_IP`, then generates:
   - `/etc/coredns/zones/db.<DOMAIN>` — authoritative SOA / NS / A / wildcard zone file
   - `/etc/coredns/zones/db.<zone>` for each zone of `DOMAINS`, through `dns-registry init`, before CoreDNS starts
   - `/etc/coredns/Corefile` — CoreDNS configuration via `envsubst`, plus one block per `DOMAINS` zone
   - `/etc/coredns/hosts` — empty seed file, populated at runtime

2. **docker-gen** starts in the background, watches `/var/run/docker.sock`, and rewrites `/etc/coredns/hosts` on every container start or stop (`DOCKERGEN_WAIT` debounce, default `5s:30s`).

3. **dns-registry** (`dns-registry serve`) polls each Traefik endpoint of `DOMAINS` every `TRAEFIK_POLL`, publishes the hosts they report as A records, serves the ACME storage and TXT update proxy on port `8081`, and exposes `/healthz`. Its state (ACME accounts, endpoint states, zone serials) is stored in the `dns_state` volume.

4. **CoreDNS** starts and serves:
   - `*.DOMAIN` → `HOST_IP` (wildcard zone, Traefik routes by `Host()` header)
   - Container names (`<name>.<DOMAIN>`) → container IPs (via hosts file, reloaded every `HOSTS_RELOAD`, default `15s`)
   - Hosts of `DOMAINS` zones → the endpoint IP that reports them; other names in those zones → `NXDOMAIN`
   - All other queries → upstream resolver (default: `1.1.1.1`)

5. All processes run under the same entrypoint script. A shared `trap` on `SIGTERM`/`SIGINT` forwards the signal to every process and waits for them.

---

## License

MIT — see [LICENSE](LICENSE).
