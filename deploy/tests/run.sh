#!/usr/bin/env bash
# Runs the deploy script tests. Needs Linux and root, and creates the real
# `lifehub` system user, so it only runs in CI or with LIFEHUB_DEPLOY_TESTS=1:
#
#   sudo env LIFEHUB_DEPLOY_TESTS=1 deploy/tests/run.sh
set -uo pipefail

[[ $(uname -s) == Linux ]] || { echo "skip: needs Linux"; exit 0; }
[[ ${CI:-} == true || ${LIFEHUB_DEPLOY_TESTS:-} == 1 ]] ||
    { echo "refusing: set LIFEHUB_DEPLOY_TESTS=1 (creates the lifehub user)" >&2; exit 2; }
[[ $EUID -eq 0 ]] || { echo "run as root" >&2; exit 2; }

here=$(cd "$(dirname "$0")" && pwd)
status=0
for t in "$here"/test_*.sh; do
    echo "# $(basename "$t")"
    bash "$t" || status=1
done
exit "$status"
