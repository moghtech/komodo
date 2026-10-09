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

# Debian 13 (glibc 2.41), like the single-arch and aio images. The binaries are built
# on bookworm (glibc 2.36), which runs on it. Unlike debian slim, it ships the
# CA certificates `km` needs to verify an https Core.
FROM gcr.io/distroless/cc-debian13

COPY --from=select /km /usr/local/bin/km

ENV KOMODO_CLI_CONFIG_PATHS="/config"

CMD [ "km" ]

LABEL org.opencontainers.image.source="https://github.com/moghtech/komodo"
LABEL org.opencontainers.image.description="Komodo CLI"
LABEL org.opencontainers.image.licenses="GPL-3.0"
