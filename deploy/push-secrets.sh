#!/usr/bin/env bash
# From the Mac: install the hub's secrets as /etc/lifehub/hub.env
# (root:root 0600) on the VPS, then restart the hub if it is running.
#
#   deploy/push-secrets.sh <hub.env.sops | hub.env> [host]
#
# A *.sops file is decrypted locally with sops (age key on the Mac only), so
# the VPS never holds the age key. Keep the encrypted file outside this repo,
# e.g. ~/.config/lifehub/hub.env.sops. See docs/deploy.md.
set -euo pipefail

src=${1:?usage: deploy/push-secrets.sh <hub.env.sops|hub.env> [host]}
HOST=${2:-${LIFEHUB_HOST:-hermes-live}}

die() { echo "error: $*" >&2; exit 1; }

work=$(mktemp -d)
chmod 700 "$work"
trap 'rm -rf -- "$work"' EXIT
plain=$work/hub.env

if [[ $src == *.sops* ]]; then
    sops --decrypt --input-type dotenv --output-type dotenv "$src" >"$plain"
else
    cp "$src" "$plain"
fi

# Only KEY=value lines, comments and blank lines.
if grep -nEv '^([A-Z_][A-Z0-9_]*=.*|#.*|[[:space:]]*)$' "$plain"; then
    die "the lines above are not KEY=value"
fi
echo "==> keys: $(grep -Eo '^[A-Z_][A-Z0-9_]*' "$plain" | paste -sd ' ' -)"

tmp=$(ssh "$HOST" 'umask 077 && mktemp -d /tmp/lifehub-secrets.XXXXXX')
trap 'rm -rf -- "$work"; ssh "$HOST" "rm -rf -- $tmp"' EXIT
scp -q "$plain" "$HOST:$tmp/hub.env"
ssh -t "$HOST" "sudo sh -c 'install -o root -g root -m 0600 $tmp/hub.env /etc/lifehub/hub.env \
    && rm -f $tmp/hub.env && systemctl try-restart lifehub-hub.service'"
echo "==> installed /etc/lifehub/hub.env on $HOST"
