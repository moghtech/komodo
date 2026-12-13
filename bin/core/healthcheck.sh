#!/bin/sh

## Komodo Core container healthcheck.
## Checks the Core `/version` route on the local server.
##
## Uses the KOMODO_PORT and KOMODO_SSL_ENABLED environment variables.
## If SSL is enabled through a mounted config file instead, the plain http
## request fails and the https request (self signed certs allowed) is tried.

port="${KOMODO_PORT:-9120}"

if [ "$KOMODO_SSL_ENABLED" = "true" ]; then
  exec curl -fsSk "https://localhost:${port}/version"
fi

curl -fs "http://localhost:${port}/version" \
  || curl -fsSk "https://localhost:${port}/version"
