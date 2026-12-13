## Assumes the latest binaries for x86_64 and aarch64 are already built (by binaries.Dockerfile).
## Since theres no heavy build here, QEMU multi-arch builds are fine for this image.

ARG BINARIES_IMAGE=ghcr.io/moghtech/komodo-binaries:2
ARG X86_64_BINARIES=${BINARIES_IMAGE}-x86_64
ARG AARCH64_BINARIES=${BINARIES_IMAGE}-aarch64

# This is required to work with COPY --from
FROM ${X86_64_BINARIES} AS x86_64
FROM ${AARCH64_BINARIES} AS aarch64

## Picks the binary for the TARGETPLATFORM. Done in its own stage,
## as the distroless image below has no shell to run `mv`.
FROM debian:trixie-slim AS select
COPY --from=x86_64 /km /arch/linux/amd64
COPY --from=aarch64 /km /arch/linux/arm64
ARG TARGETPLATFORM
RUN mv /arch/${TARGETPLATFORM} /km

# The directory custom root CAs are mounted to.
# It is created here as the final image has no shell.
RUN install -d -m 0755 /dirs/usr/local/share/ca-certificates

# Copy binaries to distroless base (Debian 13 to match the trixie builder)
FROM gcr.io/distroless/cc-debian13

COPY --from=select /km /usr/local/bin/km
COPY --from=select /dirs/ /

# Custom root CAs mounted to /usr/local/share/ca-certificates
ENV SSL_CERT_FILE="/etc/ssl/certs/ca-certificates.crt"
ENV SSL_CERT_DIR="/usr/local/share/ca-certificates"

ENV KOMODO_CLI_CONFIG_PATHS="/config"

CMD [ "km" ]

LABEL org.opencontainers.image.source="https://github.com/moghtech/komodo"
LABEL org.opencontainers.image.description="Komodo CLI"
LABEL org.opencontainers.image.licenses="GPL-3.0-or-later"
