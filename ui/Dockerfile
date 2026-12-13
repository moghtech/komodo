FROM node:26-alpine AS builder

WORKDIR /builder

COPY ./ui ./ui
COPY ./client/core/ts ./client/core/ts

# Optionally specify a specific Komodo host.
ARG VITE_KOMODO_HOST=""
ENV VITE_KOMODO_HOST=$VITE_KOMODO_HOST

# Build the client, then the ui (which links it via `file:../client/core/ts`)
RUN cd client/core/ts && npm ci && npm run build
# The supporter badge compares supporter keys with the UI's release date:
# `releaseDate` in ui/package.json, set with the version (never the day of
# this build). The production build fails without it.
RUN cd ui && npm ci && npm run build

# Copy just the static ui to scratch image
FROM scratch

COPY --from=builder /builder/ui/dist /ui

LABEL org.opencontainers.image.source="https://github.com/moghtech/komodo"
LABEL org.opencontainers.image.description="Komodo UI"
LABEL org.opencontainers.image.licenses="GPL-3.0-or-later"