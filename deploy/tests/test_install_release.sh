#!/usr/bin/env bash
# Tests for deploy/install-release.sh with systemctl, systemd-run, curl and
# journalctl mocked, in a scratch LIFEHUB_ROOT, as root. Run via run.sh.
set -uo pipefail
. "$(dirname "$0")/lib.sh"

new_sandbox
R=$LIFEHUB_ROOT
mkdir -p "$R/opt/lifehub/releases" "$R/etc/lifehub"
echo 'hub:
  bind: "127.0.0.1:7410"' >"$R/etc/lifehub/hub.yaml"
export LIFEHUB_HEALTH_TRIES=2

# The version that `current` points at, as seen by the mocks.
current_v='basename "$(readlink "$LIFEHUB_ROOT/opt/lifehub/current" 2>/dev/null)"'
mock systemd-run 'while [[ $# -gt 0 ]]; do case $1 in -p) shift 2 ;; -*) shift ;; *) break ;; esac; done; exec "$@"'
# MOCK_RESTART_FAIL / MOCK_UNHEALTHY: space-separated versions that fail.
mock systemctl "v=\$($current_v)
echo \"systemctl \$* (\$v)\" >>\"\$MOCK_LOG\"
if [[ \$1 == restart ]]; then
    sleep \"\${MOCK_RESTART_DELAY:-0}\"
    [[ \" \${MOCK_RESTART_FAIL:-} \" != *\" \$v \"* ]]
fi"
mock curl "v=\$($current_v); [[ \" \${MOCK_UNHEALTHY:-} \" != *\" \$v \"* ]] || exit 22"
mock journalctl 'echo "(journal)"'

# A fake hub binary: --version works; --check-config fails if MOCK_CHECK_FAIL=1.
make_bin() {
    local path=$T/bin-$1
    printf '#!/bin/sh\ncase "$*" in --version) echo "lifehub-hub 0.1.0" ;; *--check-config*) [ "${MOCK_CHECK_FAIL:-0}" != 1 ] ;; esac\n' >"$path"
    chmod 0755 "$path"
    echo "$path"
}

install_release() { bash "$DEPLOY/install-release.sh" "$@" >"$T/out.log" 2>&1; }
current() { basename "$(readlink "$R/opt/lifehub/current")"; }
restarts() { grep -c "^systemctl restart" "$MOCK_LOG"; }
no_staging() { ! compgen -G "$R/opt/lifehub/releases/.staging*" >/dev/null; }
# fails_with <message> <command...>: the command fails and prints <message>.
fails_with() {
    local msg=$1
    shift
    ! "$@" >"$T/out.log" 2>&1 && grep -q -- "$msg" "$T/out.log"
}
# run_env [VAR=value...] <install-release args...>
run_env() {
    local vars=()
    while [[ ${1:-} == *=* ]]; do vars+=("$1"); shift; done
    env "${vars[@]}" bash "$DEPLOY/install-release.sh" "$@"
}

check "install v1" install_release install "$(make_bin v1)" v1
check "current is v1" test "$(current)" = v1

check "failed --check-config aborts" not run_env MOCK_CHECK_FAIL=1 install "$(make_bin v2)" v2
check "  current still v1" test "$(current)" = v1

# Regression: a non-zero `systemctl restart` used to exit via set -e before
# the rollback ran, leaving `current` on the broken release.
: >"$MOCK_LOG"
check "restart failure rolls back" \
    fails_with "rolled back to v1" run_env MOCK_RESTART_FAIL=v2 install "$(make_bin v2)" v2
check "  current back on v1" test "$(current)" = v1
check "  restarted v2 then v1" test "$(grep '^systemctl restart' "$MOCK_LOG" | sed 's/.*(\(.*\))/\1/' | paste -sd ' ' -)" = "v2 v1"
check "  previous not recorded" test ! -e "$R/opt/lifehub/previous"

: >"$MOCK_LOG"
check "unhealthy start rolls back" \
    fails_with "rolled back to v1" run_env MOCK_UNHEALTHY=v3 install "$(make_bin v3)" v3
check "  current back on v1" test "$(current)" = v1
check "  two restarts" test "$(restarts)" = 2

check "restart failure on rollback is reported" \
    fails_with "not healthy after rollback" run_env MOCK_RESTART_FAIL="v3 v1" install "$(make_bin v3)" v3
check "  current is still the previous release" test "$(current)" = v1

check "install v4" install_release install "$(make_bin v4)" v4
check "  previous is v1" test "$(cat "$R/opt/lifehub/previous")" = v1
check "rollback" install_release rollback
check "  current v1, previous v4" test "$(current) $(cat "$R/opt/lifehub/previous")" = "v1 v4"
check "failed rollback restart exits non-zero" \
    fails_with "not healthy" run_env MOCK_RESTART_FAIL=v4 rollback v4

check "version '..' is rejected" fails_with "bad version" install_release install "$(make_bin dots)" ..
check "release dir intact" test -d "$R/opt/lifehub/releases"
check "no staging dirs left after failures" no_staging

# Regression: concurrent installs shared .staging, current.new and previous.
install_release rollback v1 >/dev/null 2>&1
flock "$R/opt/lifehub/install.lock" sleep 3 &
holder=$!
sleep 0.5
check "install refuses while the lock is held" fails_with "another install or rollback" install_release install "$(make_bin v5)" v5
check "rollback refuses while the lock is held" fails_with "another install or rollback" install_release rollback v4
check "  current unchanged" test "$(current)" = v1
check "  no staging dirs" no_staging
# Let the holder finish: killing flock would leave its child holding the lock.
wait "$holder"
check "  lock is free again" flock -n "$R/opt/lifehub/install.lock" true

export MOCK_RESTART_DELAY=1
bin6=$(make_bin v6)
bin7=$(make_bin v7)
bash "$DEPLOY/install-release.sh" install "$bin6" v6 >"$T/a.log" 2>&1 &
a=$!
bash "$DEPLOY/install-release.sh" install "$bin7" v7 >"$T/b.log" 2>&1 &
b=$!
wait "$a"; ra=$?
wait "$b"; rb=$?
unset MOCK_RESTART_DELAY
check "concurrent installs: exactly one succeeds" test $((ra == 0 ? 1 : 0)) -ne $((rb == 0 ? 1 : 0))
check "  the other hit the lock" grep -q "another install or rollback" "$T/a.log" "$T/b.log"
check "  current is the winner" test "$(current)" = "$([[ $ra == 0 ]] && echo v6 || echo v7)"
check "  previous is v1" test "$(cat "$R/opt/lifehub/previous")" = v1
check "  no staging dirs" no_staging

rm -rf "$T"
finish install-release
