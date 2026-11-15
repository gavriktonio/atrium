#!/usr/bin/env bash
# Registers the runner on its first start (RUNNER_TOKEN, from setup-linux.sh)
# and keeps the registration in the volume, so later starts and new images
# reuse it. Then runs the runner.
set -euo pipefail
cd /home/runner

state=$PERSIST/state
files=(.runner .credentials .credentials_rsaparams)
mkdir -p "$state" "$PERSIST/work" "$CARGO_HOME" "$RUSTUP_HOME" "$CARGO_TARGET_DIR"

if [[ -f $state/.runner ]]; then
    for f in "${files[@]}"; do cp -p "$state/$f" .; done
else
    : "${RUNNER_TOKEN:?not registered yet: rerun setup-linux.sh}"
    ./config.sh --unattended --replace \
        --url "$RUNNER_URL" --token "$RUNNER_TOKEN" \
        --name "$RUNNER_NAME" --labels "$RUNNER_LABELS" \
        --work "$PERSIST/work"
    for f in "${files[@]}"; do cp -p "$f" "$state/"; done
fi

exec ./run.sh
