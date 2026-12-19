FROM rust:1.99.1-trixie AS builder
RUN cargo install --locked cargo-strip@0.2.3 cargo-edit@0.13.13

WORKDIR /builder
COPY Cargo.toml Cargo.lock ./
COPY ./lib ./lib
COPY ./client/core/rs ./client/core/rs
COPY ./client/periphery ./client/periphery
COPY ./bin/cli ./bin/cli
COPY ./xtask ./xtask

# Set Version
ARG VERSION="0.0.0"
ARG IMAGE_TAG=""
RUN cargo set-version -p komodo_cli ${VERSION}${IMAGE_TAG:+-${IMAGE_TAG}}

# Compile bin
RUN cargo build -p komodo_cli --release && cargo strip

# The directory custom root CAs are mounted to.
# It is created here as the final image has no shell.
RUN install -d -m 0755 /dirs/usr/local/share/ca-certificates

# Copy binaries to distroless base (Debian 13 to match the trixie builder)
FROM gcr.io/distroless/cc-debian13

COPY --from=builder /builder/target/release/km /usr/local/bin/km
COPY --from=builder /dirs/ /

# Custom root CAs mounted to /usr/local/share/ca-certificates
ENV SSL_CERT_FILE="/etc/ssl/certs/ca-certificates.crt"
ENV SSL_CERT_DIR="/usr/local/share/ca-certificates"

ENV KOMODO_CLI_CONFIG_PATHS="/config"

CMD [ "km" ]

LABEL org.opencontainers.image.source="https://github.com/moghtech/komodo"
LABEL org.opencontainers.image.description="Komodo CLI"
LABEL org.opencontainers.image.licenses="GPL-3.0-or-later"