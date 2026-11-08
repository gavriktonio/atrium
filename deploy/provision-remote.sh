#!/usr/bin/env bash
# From the Mac: copy deploy/ to a private temp dir on the VPS and run
# provision.sh there with sudo. Prompts for your sudo password on the VPS.
#
#   deploy/provision-remote.sh [host]      (default host: $LIFEHUB_HOST or hermes-live)
set -euo pipefail

HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
HOST=${1:-${LIFEHUB_HOST:-hermes-live}}

tmp=$(ssh "$HOST" 'mktemp -d /tmp/lifehub-provision.XXXXXX')
trap 'ssh "$HOST" "rm -rf -- $tmp"' EXIT
scp -q -r "$HERE/provision.sh" "$HERE/install-release.sh" "$HERE/hub.example.yaml" \
    "$HERE/systemd" "$HOST:$tmp/"
ssh -t "$HOST" "sudo bash $tmp/provision.sh"
