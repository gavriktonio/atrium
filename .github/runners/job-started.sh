#!/usr/bin/env bash
# Runs before every job on a self-hosted runner (ACTIONS_RUNNER_HOOK_JOB_STARTED).
# The cargo target dir outlives jobs, so builds stay incremental; it only
# grows, so it is emptied once it passes ATRIUM_TARGET_MAX_GB (default 40).
set -euo pipefail

dir=${CARGO_TARGET_DIR:-}
max_gb=${ATRIUM_TARGET_MAX_GB:-40}
[[ -n $dir && -d $dir ]] || exit 0

used_kb=$(du -sk "$dir" | cut -f1)
if ((used_kb > max_gb * 1024 * 1024)); then
    echo "cargo target dir is $((used_kb / 1024 / 1024)) GB (over $max_gb GB): emptying it"
    find "$dir" -mindepth 1 -maxdepth 1 -exec rm -rf {} +
fi
