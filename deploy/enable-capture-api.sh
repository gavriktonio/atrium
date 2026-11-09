#!/usr/bin/env bash
# From the Mac: turn on the hub's /v1 capture API on the VPS (ADR 0009).
#
#   deploy/enable-capture-api.sh [<binary|tag>] [host]
#
# 1. Deploys a hub build that has the API (default: the local zigbuild,
#    target/x86_64-unknown-linux-musl/release/lifehub-hub) with deploy.sh.
# 2. Takes the API token from the Mac keychain (service lifehub, account
#    hub-token), creating one if there is none. The edge app reads the same
#    entry.
# 3. On the VPS, as root: sets LIFEHUB_API_TOKEN in /etc/lifehub/hub.env and
#    adds api_token_env, me and timezone under `hub:` in hub.yaml when they
#    are missing (hub.yaml is backed up first), checks the config, restarts
#    the hub and prints what the capture form will offer.
#
# The token travels in a 0600 file in a private temp dir, never in a command
# line. Prompts for sudo on the VPS. Settings: LIFEHUB_ME (default: your
# Notion name below), LIFEHUB_TIMEZONE (default: this Mac's time zone),
# LIFEHUB_OLLAMA_URL (if set and hub.yaml has no `ai:` section, one is added
# for that Ollama, e.g. http://100.64.102.74:11434, with LIFEHUB_OLLAMA_MODEL
# and no cloud fallback).
set -euo pipefail

HERE=$(cd "$(dirname "$0")" && pwd)
ref=${1:-$HERE/../target/x86_64-unknown-linux-musl/release/lifehub-hub}
HOST=${2:-${LIFEHUB_HOST:-hermes-live}}
ME=${LIFEHUB_ME:-Anton Gavrilov}
TZ_NAME=${LIFEHUB_TIMEZONE:-$(readlink /etc/localtime | sed 's|.*/zoneinfo/||')}
OLLAMA_URL=${LIFEHUB_OLLAMA_URL:-}
OLLAMA_MODEL=${LIFEHUB_OLLAMA_MODEL:-qwen3.8:27b-dflash2-nvfp4}

die() { echo "error: $*" >&2; exit 1; }
[[ $ME =~ ^[[:alnum:]\ ._@-]+$ ]] || die "LIFEHUB_ME has unexpected characters: $ME"
[[ $TZ_NAME =~ ^[A-Za-z_]+(/[A-Za-z0-9_+-]+)*$ ]] || die "bad time zone: $TZ_NAME"
[[ -z $OLLAMA_URL || $OLLAMA_URL =~ ^http://[A-Za-z0-9.:-]+$ ]] || die "bad LIFEHUB_OLLAMA_URL: $OLLAMA_URL"
[[ $OLLAMA_MODEL =~ ^[A-Za-z0-9._:/-]+$ ]] || die "bad LIFEHUB_OLLAMA_MODEL: $OLLAMA_MODEL"

echo "==> API token from the keychain (lifehub / hub-token)"
if ! token=$(security find-generic-password -s lifehub -a hub-token -w 2>/dev/null); then
    token=$(openssl rand -hex 32)
    args=(-s lifehub -a hub-token -w "$token" -T /usr/bin/security)
    [[ -d /Applications/lifehub.app ]] && args+=(-T /Applications/lifehub.app)
    security add-generic-password "${args[@]}"
    echo "    created a new token"
fi
[[ $token =~ ^[0-9a-f]{32,}$ ]] || die "the keychain token is not a hex string"

echo "==> deploying $ref"
"$HERE/deploy.sh" "$ref" "$HOST"

work=$(mktemp -d)
chmod 700 "$work"
trap 'rm -rf -- "$work"' EXIT
printf '%s' "$token" >"$work/token"
cat >"$work/apply.sh" <<'REMOTE'
set -euo pipefail
dir=$(cd "$(dirname "$0")" && pwd)
ME=$1
TZ_NAME=$2
OLLAMA_URL=${3:-}
OLLAMA_MODEL=${4:-}
env=/etc/lifehub/hub.env
yaml=/etc/lifehub/hub.yaml

echo "==> $env: LIFEHUB_API_TOKEN"
new=$(mktemp)
{ grep -v '^LIFEHUB_API_TOKEN=' "$env" || true; printf 'LIFEHUB_API_TOKEN=%s\n' "$(cat "$dir/token")"; } >"$new"
install -o root -g root -m 0600 "$new" "$env"
rm -f "$new"

echo "==> $yaml: hub.api_token_env, hub.me, hub.timezone"
cp -p "$yaml" "$yaml.bak-$(date +%Y%m%d-%H%M%S)"
add=""
grep -q '^  api_token_env:' "$yaml" || add+="  api_token_env: LIFEHUB_API_TOKEN\n"
grep -q '^  me:' "$yaml" || add+="  me: $ME\n"
grep -q '^  timezone:' "$yaml" || add+="  timezone: $TZ_NAME\n"
if [[ -n $add ]]; then
    awk -v add="$add" '{ print } /^hub:[[:space:]]*$/ { printf "%s", add }' "$yaml" >"$yaml.new"
    chown root:lifehub "$yaml.new"
    chmod 0640 "$yaml.new"
    mv "$yaml.new" "$yaml"
else
    echo "    already set"
fi
if grep -q '^ai:' "$yaml"; then
    :
elif [[ -n $OLLAMA_URL ]]; then
    echo "    adding ai: Ollama at $OLLAMA_URL, no cloud fallback"
    printf '\nai:\n  ollama_url: %s\n  ollama_model: %s\n  cloud: none\n' "$OLLAMA_URL" "$OLLAMA_MODEL" >>"$yaml"
else
    echo "    note: no ai: section, so captures get no guesses yet"
fi

echo "==> checking the config"
lifehub-install-release check
systemctl restart lifehub-hub.service
for _ in $(seq 20); do
    curl -fsS "http://$(tailscale ip -4):7410/health" >/dev/null 2>&1 && break
    sleep 1
done
systemctl is-active --quiet lifehub-hub.service || { journalctl -u lifehub-hub -n 30 --no-pager; exit 1; }

echo "==> what the capture form will offer"
set -a; . "$env"; set +a
runuser -u lifehub -- /opt/lifehub/current/lifehub-hub --config "$yaml" registry
REMOTE

tmp=$(ssh "$HOST" 'umask 077 && mktemp -d /tmp/lifehub-api.XXXXXX')
trap 'rm -rf -- "$work"; ssh "$HOST" "rm -rf -- $tmp"' EXIT
scp -q "$work/token" "$work/apply.sh" "$HOST:$tmp/"
ssh -t "$HOST" "sudo bash $tmp/apply.sh $(printf '%q' "$ME") $(printf '%q' "$TZ_NAME") $(printf '%q' "$OLLAMA_URL") $(printf '%q' "$OLLAMA_MODEL")"

echo "==> checking the API from this Mac"
if curl -fsS -m 8 -H "Authorization: Bearer $token" "http://$HOST:7410/v1/form-options" >/dev/null; then
    echo "    ok: the edge app can reach the hub"
else
    echo "    the hub does not answer on $HOST:7410 from this Mac. Allow it in the"
    echo "    Tailscale admin console (Access controls), see docs/deploy.md:"
    echo '    { "src": ["autogroup:member"], "dst": ["tag:hermes-server"], "ip": ["tcp:7410"] }'
fi
echo
echo "Add LIFEHUB_API_TOKEN to your encrypted hub.env too, or the next"
echo "deploy/push-secrets.sh will drop it:"
echo "    security find-generic-password -s lifehub -a hub-token -w"
