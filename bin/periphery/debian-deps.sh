#!/bin/bash

## Periphery deps installer.
## Run with bash: any failing step fails the image build,
## rather than shipping an image without its dependencies.

set -euo pipefail

apt-get update
apt-get install -y git curl wget ca-certificates age

install -m 0755 -d /etc/apt/keyrings
curl -fsSL https://download.docker.com/linux/debian/gpg -o /etc/apt/keyrings/docker.asc
chmod a+r /etc/apt/keyrings/docker.asc

ARCH="$(dpkg --print-architecture)"
CODENAME="$(. /etc/os-release && echo "$VERSION_CODENAME")"
echo "deb [arch=${ARCH} signed-by=/etc/apt/keyrings/docker.asc] https://download.docker.com/linux/debian ${CODENAME} stable" \
  > /etc/apt/sources.list.d/docker.list

apt-get update

# apt-get install -y docker-ce docker-ce-cli containerd.io docker-buildx-plugin docker-compose-plugin
apt-get install -y docker-ce-cli docker-buildx-plugin docker-compose-plugin

# Sops only available as a binary
SOPS_VERSION="v3.13.3"
ARCH=$(dpkg --print-architecture)
curl -L "https://github.com/getsops/sops/releases/download/${SOPS_VERSION}/sops-${SOPS_VERSION}.linux.${ARCH}" -o /usr/local/bin/sops
chmod +x /usr/local/bin/sops

rm -rf /var/lib/apt/lists/*

# Starship prompt, a pinned release checked against its sha256.
STARSHIP_VERSION="v1.26.0"
case "${ARCH}" in
  amd64)
    STARSHIP_TARGET="x86_64-unknown-linux-musl"
    STARSHIP_SHA256="b7c232b0e8249d8e55a40beb79c5c43a7d370f3f9408bd215deb0170daeaadf3"
    ;;
  arm64)
    STARSHIP_TARGET="aarch64-unknown-linux-musl"
    STARSHIP_SHA256="dc30189378d2f2e287384e8a692d3f95ad1df64cf0e8c36aa9201516028aed6b"
    ;;
  *)
    echo "No starship release pinned for architecture ${ARCH}" >&2
    exit 1
    ;;
esac
curl -fsSL -o /tmp/starship.tar.gz \
  "https://github.com/starship/starship/releases/download/${STARSHIP_VERSION}/starship-${STARSHIP_TARGET}.tar.gz"
echo "${STARSHIP_SHA256}  /tmp/starship.tar.gz" | sha256sum -c -
tar -xzf /tmp/starship.tar.gz -C /tmp starship
install -m 0755 /tmp/starship /usr/local/bin/starship
rm /tmp/starship /tmp/starship.tar.gz
echo 'export STARSHIP_CONFIG=/starship.toml' >> /root/.bashrc
echo 'eval "$(starship init bash)"' >> /root/.bashrc

# Fail the build if a dependency is missing.
git --version
curl --version
docker --version
docker compose version
docker buildx version
starship --version
