#!/usr/bin/env bash
# Opt-in: installs Atrium's VPS embedder, tier 3 of ADR 0008. llama.cpp's
# llama-server serves Qwen3-Embedding-0.6B (Q8_0) on 127.0.0.1:8090 as a
# sandboxed transient user (systemd DynamicUser). Run as root on the VPS
# (Ubuntu 24.04, x86-64) from a copy of deploy/; docs/deploy.md has the
# runbook. Idempotent: re-running keeps verified downloads.
#
# It only touches:
#   /opt/atrium-embed, /etc/systemd/system/atrium-embed.service
# It installs no packages, never edits /etc/atrium/hub.yaml (add the
# embedder there by hand) and never touches Hermes.
#
# Both downloads are pinned and checked against SHA-256 sums:
# - llama.cpp release b12063 (2026-11-03), the CPU build for Ubuntu x64;
#   the sum is the one GitHub lists for the release asset.
# - Qwen/Qwen3-Embedding-0.6B-GGUF at commit 370f27d7, the Q8_0 file; the sum
#   is Hugging Face's LFS oid, and the same bytes as Ollama's
#   qwen3-embedding:0.6b, so the Mac, the PC and the VPS embed alike.
#
# ATRIUM_ROOT prefixes every path, and ATRIUM_EMBED_CACHE (a directory with
# the two files) replaces the downloads, for deploy/tests only.
set -euo pipefail

HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
R=${ATRIUM_ROOT:-}
UNIT=atrium-embed.service
PORT=8090
BASE=$R/opt/atrium-embed

LLAMA_TAG=b12063
LLAMA_TARBALL=llama-$LLAMA_TAG-bin-ubuntu-x64.tar.gz
LLAMA_URL=https://github.com/ggml-org/llama.cpp/releases/download/$LLAMA_TAG/$LLAMA_TARBALL
LLAMA_SHA256=b57e6b6df9b5af6a6ace2a0648bceda447ad95eca36b1cb2cef4a944b0ab4a76
MODEL_REV=370f27d7550e0def9b39c1f16d3fbaa13aa67728
MODEL_FILE=Qwen3-Embedding-0.6B-Q8_0.gguf
MODEL_URL=https://huggingface.co/Qwen/Qwen3-Embedding-0.6B-GGUF/resolve/$MODEL_REV/$MODEL_FILE
MODEL_SHA256=06507c7b42688469c4e7298b0a1e16deff06caf291cf0a5b278c308249c3e439
if [[ -n $R ]]; then
    # Tests ship small stand-ins with their own sums.
    LLAMA_SHA256=${ATRIUM_EMBED_LLAMA_SHA256:-$LLAMA_SHA256}
    MODEL_SHA256=${ATRIUM_EMBED_MODEL_SHA256:-$MODEL_SHA256}
fi

die() { echo "error: $*" >&2; exit 1; }
log() { echo "==> $*"; }

not_symlink() {
    local p
    for p in "$@"; do
        [[ ! -L $p ]] || die "$p is a symlink; refusing to continue (check for tampering)"
    done
}

sha_ok() { [[ $(sha256sum "$1" | cut -d' ' -f1) == "$2" ]]; }

# fetch <name> <url> <sha256> <dest>: download (or take from the test cache)
# and verify before anything is installed.
fetch() {
    local name=$1 url=$2 sum=$3 dest=$4
    if [[ -n ${ATRIUM_EMBED_CACHE:-} ]]; then
        cp "$ATRIUM_EMBED_CACHE/$name" "$dest"
    else
        log "downloading $url"
        curl -fsSL --proto '=https' --tlsv1.2 --retry 3 -o "$dest" "$url"
    fi
    sha_ok "$dest" "$sum" || die "$name: SHA-256 mismatch (expected $sum); nothing installed"
}

[[ $EUID -eq 0 ]] || die "run as root (sudo $0)"
command -v systemctl >/dev/null || die "systemd is required"
for tool in sha256sum tar; do
    command -v "$tool" >/dev/null || die "$tool is required"
done
[[ -n ${ATRIUM_EMBED_CACHE:-} ]] || command -v curl >/dev/null || die "curl is required"
[[ -n $R || $(uname -m) == x86_64 ]] || die "the pinned llama.cpp build is for x86-64"
[[ -f $HERE/systemd/$UNIT ]] || die "missing $HERE/systemd/$UNIT"

# 1. The port: free, or already ours.
if command -v ss >/dev/null && ss -Hltnp "sport = :$PORT" | grep -v llama-server | grep -q .; then
    ss -Hltnp "sport = :$PORT" >&2
    die "something else listens on port $PORT"
fi

# 2. Directories, root-owned and read-only to the service.
not_symlink "$BASE" "$BASE/models" "$BASE/llama-$LLAMA_TAG"
install -d -o root -g root -m 0755 "$BASE" "$BASE/models"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

# 3. llama.cpp, unpacked once per release.
llama_dir=$BASE/llama-$LLAMA_TAG
if [[ -x $llama_dir/llama-server ]]; then
    log "llama.cpp $LLAMA_TAG already installed"
else
    fetch "$LLAMA_TARBALL" "$LLAMA_URL" "$LLAMA_SHA256" "$tmp/llama.tar.gz"
    mkdir "$tmp/x"
    tar -xzf "$tmp/llama.tar.gz" -C "$tmp/x" --no-same-owner --no-same-permissions
    [[ -x $tmp/x/llama-$LLAMA_TAG/llama-server ]] || die "$LLAMA_TARBALL has no llama-$LLAMA_TAG/llama-server"
    chown -R root:root "$tmp/x/llama-$LLAMA_TAG"
    chmod -R u=rwX,go=rX "$tmp/x/llama-$LLAMA_TAG"
    mv "$tmp/x/llama-$LLAMA_TAG" "$llama_dir"
    log "installed llama.cpp $LLAMA_TAG"
fi
if command -v ldd >/dev/null && ldd "$llama_dir/llama-server" | grep -q 'not found'; then
    ldd "$llama_dir/llama-server" | grep 'not found' >&2
    die "missing shared libraries; install them (e.g. apt-get install libgomp1) and re-run"
fi
not_symlink "$BASE/llama.new"
ln -sfn "llama-$LLAMA_TAG" "$BASE/llama.new"
mv -T "$BASE/llama.new" "$BASE/llama"
for old in "$BASE"/llama-b*; do
    [[ $old == "$llama_dir" || ! -d $old ]] || { log "removing old $(basename "$old")"; rm -rf "$old"; }
done

# 4. The weights, verified on every run (a few seconds).
model=$BASE/models/$MODEL_FILE
not_symlink "$model"
if [[ -f $model ]] && sha_ok "$model" "$MODEL_SHA256"; then
    log "$MODEL_FILE already installed"
else
    fetch "$MODEL_FILE" "$MODEL_URL" "$MODEL_SHA256" "$tmp/model.gguf"
    install -o root -g root -m 0644 "$tmp/model.gguf" "$model"
    log "installed $MODEL_FILE"
fi

# 5. The unit.
unit_path=$R/etc/systemd/system/$UNIT
install -d -o root -g root -m 0755 "$R/etc/systemd/system"
not_symlink "$unit_path"
if ! cmp -s "$HERE/systemd/$UNIT" "$unit_path"; then
    log "installing $UNIT"
    install -o root -g root -m 0644 "$HERE/systemd/$UNIT" "$unit_path"
fi
systemctl daemon-reload
if command -v systemd-analyze >/dev/null; then
    systemd-analyze verify "$unit_path" ||
        echo "warning: systemd-analyze verify reported problems (see above)" >&2
fi
systemctl enable "$UNIT"
systemctl restart "$UNIT" || die "$UNIT did not start; see: journalctl -u $UNIT"

# 6. Smoke test: one embedding of the space's width.
log "waiting for the embedder on 127.0.0.1:$PORT"
for _ in $(seq 1 60); do
    curl -fsS "http://127.0.0.1:$PORT/health" >/dev/null 2>&1 && break
    sleep 1
done
reply=$(curl -fsS "http://127.0.0.1:$PORT/v1/embeddings" -H 'Content-Type: application/json' \
    -d '{"model": "qwen3-embedding-0.6b", "input": ["atrium embedder check"]}') ||
    die "the embedder did not answer; see: journalctl -u $UNIT"
dims=$(grep -o '"embedding":\[[^]]*\]' <<<"$reply" | tr ',' '\n' | wc -l)
[[ $dims -eq 1024 ]] || die "expected a 1024-dimension embedding, got $dims"
log "embedder up: 1024 dimensions on 127.0.0.1:$PORT"
echo "Next: add it to kb.embedders in /etc/atrium/hub.yaml (docs/deploy.md#vps-embedder-tier-3)."
