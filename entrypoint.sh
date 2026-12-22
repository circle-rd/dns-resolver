#!/bin/sh
# dns-resolver — unified entrypoint
# Generates the Corefile and the DOMAIN zone file from templates using envsubst, writes the zone
# files of DOMAINS through dns-registry, then starts docker-gen, the registry and CoreDNS.
set -e

: "${DOMAIN:?DOMAIN environment variable is required}"
: "${HOST_IP:?HOST_IP environment variable is required}"
DNS_UPSTREAM="${DNS_UPSTREAM:-1.1.1.1}"
DNS_AUTHORITATIVE="${DNS_AUTHORITATIVE:-true}"
ACME_DNS_ENABLED="${ACME_DNS_ENABLED:-false}"
# Reload intervals — how often CoreDNS re-reads files changed by docker-gen.
HOSTS_RELOAD="${HOSTS_RELOAD:-15s}"
ZONE_RELOAD="${ZONE_RELOAD:-30s}"
# docker-gen debounce — wait at least MIN before rewriting, at most MAX.
DOCKERGEN_WAIT="${DOCKERGEN_WAIT:-5s:30s}"
export DNS_UPSTREAM HOSTS_RELOAD ZONE_RELOAD DOCKERGEN_WAIT

echo "=== DNS Resolver (CoreDNS + docker-gen + dns-registry) ==="
echo "  Domain       : ${DOMAIN}"
echo "  Host IP      : ${HOST_IP}"
echo "  Upstream DNS : ${DNS_UPSTREAM}"
echo "  Authoritative: ${DNS_AUTHORITATIVE}"
echo "  ACME DNS-01  : ${ACME_DNS_ENABLED}"
echo "  Hosts reload : ${HOSTS_RELOAD}  (CoreDNS re-reads /etc/coredns/hosts)"
echo "  Zone reload  : ${ZONE_RELOAD}  (CoreDNS re-reads the zone file)"
echo "  docker-gen   : wait ${DOCKERGEN_WAIT}  (min:max debounce)"
echo "  Registry     : DOMAINS=${DOMAINS:-<none>}"

# ── Zone serial — date-based (YYYYMMDDNN) for the DOMAIN zone ───────────────
SERIAL="$(date -u +'%Y%m%d%H')"
export SERIAL

# ── Domain-zone forward directive ──────────────────────────────────────────
# DNS_AUTHORITATIVE=true  (default) → no forward directive in the domain block
#   → unknown domain names return NXDOMAIN (fully authoritative behaviour)
# DNS_AUTHORITATIVE=false → add forward to upstream inside the domain block
#   → split-horizon: known names return HOST_IP, unknown names are forwarded
if [ "${DNS_AUTHORITATIVE}" = "false" ]; then
    DNS_DOMAIN_FORWARD="forward . ${DNS_UPSTREAM}"
else
    DNS_DOMAIN_FORWARD=""
fi
export DNS_DOMAIN_FORWARD

# ── ACME DNS-01 forward block ───────────────────────────────────────────────
# ACME_DNS_ENABLED=true → forwards auth.${DOMAIN} queries to the internal acme-dns sidecar.
# Required for DOMAINS zones too: the CA resolves the CNAME target under auth.${DOMAIN}.
if [ "${ACME_DNS_ENABLED}" = "true" ]; then
    ACME_DNS_BLOCK="# ── ACME DNS-01 challenge zone ──────────────────────────────────────────────────
# Proxy all auth.${DOMAIN} queries to the acme-dns sidecar.
auth.${DOMAIN}:53 {
    forward . acme-dns:53
    errors
    log
}"
else
    ACME_DNS_BLOCK=""
fi
export ACME_DNS_BLOCK

# ── Generate zone file ─────────────────────────────────────────────────────
# envsubst is called with an explicit variable list so that DNS zone
# directives starting with $ (e.g. $TTL, $ORIGIN) are NOT substituted.
mkdir -p /etc/coredns/zones
ZONE_FILE="/etc/coredns/zones/db.${DOMAIN}"
ZONE_TMP="/etc/coredns/zones/.db.${DOMAIN}.tmp"
envsubst '${DOMAIN} ${HOST_IP} ${SERIAL}' \
    < /templates/zone.template \
    > "${ZONE_TMP}"
sync
mv "${ZONE_TMP}" "${ZONE_FILE}"

# ── Zone files of DOMAINS ──────────────────────────────────────────────────
# Written before CoreDNS starts. Writes /etc/coredns/zones.conf (server blocks), appended below.
dns-registry init

# ── Generate Corefile ──────────────────────────────────────────────────────
envsubst '${DOMAIN} ${DNS_UPSTREAM} ${DNS_DOMAIN_FORWARD} ${ACME_DNS_BLOCK} ${HOSTS_RELOAD} ${ZONE_RELOAD}' \
    < /templates/Corefile.template \
    > /etc/coredns/Corefile
printf "\n" >> /etc/coredns/Corefile
cat /etc/coredns/zones.conf >> /etc/coredns/Corefile

# Seed an empty hosts file (populated at runtime by docker-gen)
touch /etc/coredns/hosts

echo "=== Generated Corefile ==="
cat /etc/coredns/Corefile
echo "=========================="

# ── Process supervision ────────────────────────────────────────────────────
# Each child runs under a wrapper that forwards SIGTERM / SIGINT to it and reports its exit status
# on the FIFO read below. The first child to exit stops the two others, and its status becomes the
# container status.
RUN_DIR=/run/dns-resolver
EVENTS="${RUN_DIR}/exit-events"
mkdir -p "${RUN_DIR}"
rm -f "${EVENTS}"
mkfifo "${EVENTS}"
exec 3<>"${EVENTS}"
rm -f "${EVENTS}"

start_child() {
    name="$1"
    shift
    (
        "$@" 3>&- &
        child=$!
        trap 'kill -TERM "${child}" 2>/dev/null' TERM INT
        status=0
        while :; do
            if wait "${child}"; then
                status=0
            else
                status=$?
            fi
            kill -0 "${child}" 2>/dev/null || break
        done
        printf '%s %s\n' "${name}" "${status}" >&3
    ) &
}

terminate() {
    if [ -n "${STOPPING}" ]; then
        return 0
    fi
    STOPPING=1
    kill -TERM "${DOCKER_GEN_PID}" "${REGISTRY_PID}" "${COREDNS_PID}" 2>/dev/null || true
}
trap terminate TERM INT

# Start docker-gen — watches Docker socket and rewrites the hosts file on every container start/stop
# (debounce set by DOCKERGEN_WAIT).
start_child docker-gen docker-gen -watch -wait "${DOCKERGEN_WAIT}" /templates/hosts.tmpl /etc/coredns/hosts
DOCKER_GEN_PID=$!
echo "docker-gen started (PID ${DOCKER_GEN_PID})"

# Start the registry: polls Traefik, serves zone updates and the ACME storage API.
start_child dns-registry dns-registry serve
REGISTRY_PID=$!
echo "dns-registry started (PID ${REGISTRY_PID})"

start_child coredns coredns -conf /etc/coredns/Corefile
COREDNS_PID=$!
echo "coredns started (PID ${COREDNS_PID})"

REPORTED=0
EXIT_STATUS=0
while [ "${REPORTED}" -lt 3 ]; do
    # Interrupted by a trapped signal: read again.
    if ! read -r CHILD_NAME CHILD_STATUS <&3; then
        continue
    fi
    REPORTED=$((REPORTED + 1))
    echo "${CHILD_NAME} exited with status ${CHILD_STATUS}"
    if [ "${REPORTED}" -eq 1 ]; then
        # A crash sets the container status. A requested stop exits 0.
        if [ -z "${STOPPING}" ]; then
            EXIT_STATUS="${CHILD_STATUS}"
        fi
        terminate
    fi
done
wait "${DOCKER_GEN_PID}" "${REGISTRY_PID}" "${COREDNS_PID}" 2>/dev/null || true
exit "${EXIT_STATUS}"
