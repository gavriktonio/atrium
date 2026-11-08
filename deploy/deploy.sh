#!/usr/bin/env bash
# From the Mac: deploy a hub binary to the VPS and restart it, with
# automatic rollback if the health check fails.
#
#   deploy/deploy.sh <tag> [host]           GitHub release asset, e.g. v0.1.0 (needs gh)
#   deploy/deploy.sh <path/to/binary> [host] a local linux x86_64 build (cargo zigbuild)
#
# Default host: $LIFEHUB_HOST or hermes-live. Prompts for sudo on the VPS.
set -euo pipefail

ASSET=lifehub-hub-x86_64-linux-musl
REPO=${LIFEHUB_REPO:-gavriktonio/lifehub}
ref=${1:?usage: deploy/deploy.sh <tag|binary> [host]}
HOST=${2:-${LIFEHUB_HOST:-hermes-live}}

die() { echo "error: $*" >&2; exit 1; }

work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT

if [[ -f $ref ]]; then
    bin=$ref
    version=""   # derived on the VPS from --version and the checksum
else
    [[ $ref =~ ^v[0-9A-Za-z._+-]+$ ]] || die "'$ref' is neither a file nor a tag like v0.1.0"
    echo "==> downloading $ASSET from release $ref"
    gh release download "$ref" --repo "$REPO" --pattern "$ASSET*" --dir "$work"
    (cd "$work" && shasum -a 256 -c "$ASSET.sha256")
    bin=$work/$ASSET
    version=$ref
fi

file "$bin" | grep -q 'ELF 64-bit.*x86-64' || die "$bin is not a linux x86_64 binary"

tmp=$(ssh "$HOST" 'mktemp -d /tmp/lifehub-deploy.XXXXXX')
trap 'rm -rf -- "$work"; ssh "$HOST" "rm -rf -- $tmp"' EXIT
echo "==> copying to $HOST"
scp -q "$bin" "$HOST:$tmp/lifehub-hub"
ssh -t "$HOST" "sudo lifehub-install-release install $tmp/lifehub-hub $version"
