## All in one, multi stage compile + runtime Docker build for your architecture.

FROM rust:1.99.1-trixie AS builder
RUN cargo install --locked cargo-strip@0.2.3 cargo-edit@0.13.13

WORKDIR /builder
COPY Cargo.toml Cargo.lock ./
COPY ./lib ./lib
COPY ./client/core/rs ./client/core/rs
COPY ./client/periphery ./client/periphery
COPY ./bin/periphery ./bin/periphery
COPY ./xtask ./xtask

# Set Version
ARG VERSION="0.0.0"
ARG IMAGE_TAG=""
RUN cargo set-version -p komodo_periphery ${VERSION}${IMAGE_TAG:+-${IMAGE_TAG}}

# Compile app
RUN cargo build -p komodo_periphery --release && cargo strip

# Final Image
FROM debian:trixie-slim

COPY ./bin/periphery/starship.toml /starship.toml
COPY ./bin/periphery/debian-deps.sh .
RUN bash ./debian-deps.sh && rm ./debian-deps.sh

COPY --from=builder /builder/target/release/periphery /usr/local/bin/periphery

COPY ./bin/entrypoint.sh /usr/local/bin/entrypoint.sh
RUN chmod +x /usr/local/bin/entrypoint.sh

# Custom root CAs mounted to /usr/local/share/ca-certificates
ENV SSL_CERT_FILE="/etc/ssl/certs/ca-certificates.crt"
ENV SSL_CERT_DIR="/usr/local/share/ca-certificates"

EXPOSE 8120

# Config files mounted into /config are loaded when their whole name matches
# the default keyword `*config.*`, eg. /config/config.toml or /config/periphery.config.toml.
ENV PERIPHERY_CONFIG_PATHS="/config"
# Change the default in container to /config/keys to match Core.
# The environment overrides `private_key` in a config file: to change
# the key, set PERIPHERY_PRIVATE_KEY (or PERIPHERY_PRIVATE_KEY_FILE) on the container.
ENV PERIPHERY_PRIVATE_KEY="file:/config/keys/periphery.key"
# Periphery creates this file while connected to Core, and removes it on disconnect.
# Also overrides `health_file` in a config file, set PERIPHERY_HEALTH_FILE on the container instead.
ENV PERIPHERY_HEALTH_FILE="/tmp/periphery-healthy"

ENTRYPOINT [ "entrypoint.sh" ]
CMD [ "periphery" ]

# Healthy while Periphery has an active connection to Core (either direction).
# Can be disabled with `healthcheck: disable: true` in compose.
HEALTHCHECK --timeout=5s --start-period=30s --start-interval=1s \
  CMD test -f "$PERIPHERY_HEALTH_FILE"

# Label to prevent Komodo from stopping with StopAllContainers
LABEL komodo.skip="true"
# Label for ghcr
LABEL org.opencontainers.image.source="https://github.com/moghtech/komodo"
LABEL org.opencontainers.image.description="Komodo Periphery"
LABEL org.opencontainers.image.licenses="GPL-3.0-or-later"
