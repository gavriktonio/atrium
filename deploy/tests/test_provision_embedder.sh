#!/usr/bin/env bash
# Tests for deploy/provision-embedder.sh, in a scratch ATRIUM_ROOT, as root.
# Small stand-ins replace the llama.cpp tarball and the GGUF weights.
# Run via deploy/tests/run.sh.
set -uo pipefail
. "$(dirname "$0")/lib.sh"

TAG=b12063
MODEL=Qwen3-Embedding-0.6B-Q8_0.gguf

# setup: fresh sandbox, mocks and a download cache with matching sums.
setup() {
    new_sandbox
    R=$ATRIUM_ROOT
    mock systemctl 'echo "systemctl $*" >>"$MOCK_LOG"'
    mock systemd-analyze 'exit 0'
    mock ss 'exit 0'
    mock ldd 'echo "libc.so.6 => /lib/libc.so.6"'
    mock sleep 'exit 0'
    # Health answers; an embedding request gets 1024 numbers.
    mock curl 'if [[ $* == *v1/embeddings* ]]; then printf "{\"data\":[{\"embedding\":[%s],\"index\":0}]}" "$(seq -s, 1 1024)"; fi'
    mkdir -p "$T/build/llama-$TAG" "$T/cache"
    printf '#!/bin/sh\n' >"$T/build/llama-$TAG/llama-server"
    chmod 0700 "$T/build/llama-$TAG/llama-server"
    tar -czf "$T/cache/llama-$TAG-bin-ubuntu-x64.tar.gz" -C "$T/build" "llama-$TAG"
    echo "weights" >"$T/cache/$MODEL"
    export ATRIUM_EMBED_CACHE=$T/cache
    ATRIUM_EMBED_LLAMA_SHA256=$(sha256sum "$T/cache/llama-$TAG-bin-ubuntu-x64.tar.gz" | cut -d' ' -f1)
    ATRIUM_EMBED_MODEL_SHA256=$(sha256sum "$T/cache/$MODEL" | cut -d' ' -f1)
    export ATRIUM_EMBED_LLAMA_SHA256 ATRIUM_EMBED_MODEL_SHA256
}

provision() { bash "$DEPLOY/provision-embedder.sh" >"$T/out.log" 2>&1; }

setup
check "fresh provision succeeds" provision
check "unit installed" test -f "$R/etc/systemd/system/atrium-embed.service"
check "llama points at the pinned release" test "$(readlink "$R/opt/atrium-embed/llama")" = "llama-$TAG"
check "binary is root-owned, not group-writable" \
    test "$(owner_mode "$R/opt/atrium-embed/llama-$TAG/llama-server")" = "root:root 755"
check "weights are root 644" test "$(owner_mode "$R/opt/atrium-embed/models/$MODEL")" = "root:root 644"
check "service enabled and restarted" grep -q "restart atrium-embed.service" "$MOCK_LOG"
check "smoke test saw 1024 dimensions" grep -q "1024 dimensions" "$T/out.log"

# Re-running keeps verified files: no download needed.
mv "$T/cache" "$T/cache.away"
check "re-provision succeeds without downloads" provision
mv "$T/cache.away" "$T/cache"

# A tampered model file is replaced from a verified download.
echo "tampered" >"$R/opt/atrium-embed/models/$MODEL"
check "re-provision replaces a tampered model" provision
check "model is the verified one again" grep -q weights "$R/opt/atrium-embed/models/$MODEL"

# A download that does not match its sum is refused, and nothing changes.
setup
echo "evil" >>"$T/cache/$MODEL"
check "a bad model download is refused" not provision
check "refusal names the mismatch" grep -q "SHA-256 mismatch" "$T/out.log"
check "no model installed" test ! -e "$R/opt/atrium-embed/models/$MODEL"

setup
export ATRIUM_EMBED_LLAMA_SHA256=0000000000000000000000000000000000000000000000000000000000000000
check "a bad llama.cpp download is refused" not provision
check "no llama.cpp installed" test ! -e "$R/opt/atrium-embed/llama-$TAG"

setup
mock ldd 'echo "libgomp.so.1 => not found"'
check "missing shared libraries stop it" not provision
check "the hint names libgomp1" grep -q libgomp1 "$T/out.log"

setup
mock ss 'echo "LISTEN 0 4096 127.0.0.1:8090 0.0.0.0:* users:((\"python3\",pid=1,fd=3))"'
check "a foreign listener on 8090 stops it" not provision
check "no unit installed then" test ! -e "$R/etc/systemd/system/atrium-embed.service"

finish provision-embedder
