# dns-resolver — CoreDNS + docker-gen + dns-registry (Rust) in one image.
#
# Stage 1 builds the registry from the committed Cargo.lock (--locked) on Alpine (musl).
# Stage 2 copies CoreDNS and docker-gen from their pinned upstream images onto the Alpine runtime.

FROM rust:1.100.0-alpine3.24 AS registry-build
WORKDIR /src
COPY registry/ ./
RUN cargo build --release --locked --bin dns-registry \
    && strip target/release/dns-registry

FROM coredns/coredns:1.15.0 AS coredns-bin
FROM nginxproxy/docker-gen:0.18.0 AS docker-gen-bin

FROM alpine:3.24.4

RUN apk add --no-cache gettext

COPY --from=coredns-bin /coredns /usr/local/bin/coredns
COPY --from=docker-gen-bin /usr/local/bin/docker-gen /usr/local/bin/docker-gen
COPY --from=registry-build /src/target/release/dns-registry /usr/local/bin/dns-registry

COPY entrypoint.sh Corefile.template zone.template templates/hosts.tmpl /templates/
RUN chmod +x /templates/entrypoint.sh \
    && mkdir -p /etc/coredns/zones /var/lib/dns-resolver

EXPOSE 53/udp 53/tcp 8081/tcp

ENTRYPOINT ["/templates/entrypoint.sh"]
