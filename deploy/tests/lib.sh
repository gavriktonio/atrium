# Shared helpers for the deploy script tests. Sourced, not run.
# shellcheck shell=bash

# Used by the test scripts that source this file.
# shellcheck disable=SC2034
DEPLOY=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
FAILS=0

pass() { echo "ok - $*"; }
fail() { echo "not ok - $*"; FAILS=$((FAILS + 1)); }

# check <description> <command...>: passes if the command succeeds.
check() {
    local desc=$1
    shift
    if "$@"; then pass "$desc"; else fail "$desc"; fi
}

# not <command...>: succeeds if the command fails.
not() { ! "$@"; }

# owner_mode <path> -> "user:group mode", without following symlinks.
owner_mode() { stat -c '%U:%G %a' -- "$1"; }

# Fresh scratch dir (traversable by the lifehub user) with a mocks/ dir first
# on PATH. Sets T, MOCKS, LIFEHUB_ROOT and MOCK_LOG.
new_sandbox() {
    T=$(mktemp -d /tmp/lifehub-deploy-test.XXXXXX)
    chmod 0755 "$T"
    MOCKS=$T/mocks
    mkdir -p "$MOCKS" "$T/root"
    export LIFEHUB_ROOT=$T/root
    export MOCK_LOG=$T/mock.log
    : >"$MOCK_LOG"
    export PATH="$MOCKS:$ORIG_PATH"
}

# mock <name> <body>: writes an executable mocks/<name>.
mock() {
    printf '#!/usr/bin/env bash\n%s\n' "$2" >"$MOCKS/$1"
    chmod 0755 "$MOCKS/$1"
}

ORIG_PATH=$PATH

finish() {
    echo
    if [[ $FAILS -eq 0 ]]; then echo "all passed: $1"; else echo "$FAILS failed: $1"; fi
    exit "$FAILS"
}
