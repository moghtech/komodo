## Assumes the latest binaries for the required arch are already built (by binaries.Dockerfile).

ARG BINARIES_IMAGE=ghcr.io/moghtech/komodo-binaries:2

# This is required to work with COPY --from
FROM ${BINARIES_IMAGE} AS binaries

# The directory custom root CAs are mounted to.
# It is created here as the final image has no shell.
FROM debian:trixie-slim AS dirs
RUN install -d -m 0755 /dirs/usr/local/share/ca-certificates

# Copy binaries to distroless base (Debian 13 to match the trixie builder)
FROM gcr.io/distroless/cc-debian13

COPY --from=binaries /km /usr/local/bin/km
COPY --from=dirs /dirs/ /

# Custom root CAs mounted to /usr/local/share/ca-certificates
ENV SSL_CERT_FILE="/etc/ssl/certs/ca-certificates.crt"
ENV SSL_CERT_DIR="/usr/local/share/ca-certificates"

ENV KOMODO_CLI_CONFIG_PATHS="/config"

CMD [ "km" ]

LABEL org.opencontainers.image.source="https://github.com/moghtech/komodo"
LABEL org.opencontainers.image.description="Komodo CLI"
LABEL org.opencontainers.image.licenses="GPL-3.0-or-later"
