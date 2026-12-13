#!/bin/bash

## Add the root CAs mounted to /usr/local/share/ca-certificates to the
## system store, for whatever else runs in the container (git, curl,
## the commands of a terminal). Core and Periphery themselves read
## the directory as mounted (SSL_CERT_DIR), so this is skipped where
## the store can't be written: as another user than root, or on a
## read-only root filesystem.
if [ -w /etc/ssl/certs ]; then
  update-ca-certificates
fi

## Let the actual command take over
exec "$@"
