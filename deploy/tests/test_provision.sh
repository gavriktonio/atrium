#!/usr/bin/env bash
# Tests for deploy/provision.sh, in a scratch ATRIUM_ROOT, as root.
# Creates the real `atrium` system user. Run via deploy/tests/run.sh.
set -uo pipefail
. "$(dirname "$0")/lib.sh"

new_sandbox
mock systemctl 'echo "systemctl $*" >>"$MOCK_LOG"'
mock systemd-analyze 'exit 0'
mock tailscale 'echo 100.100.1.2'
mock ss 'exit 0'
R=$ATRIUM_ROOT
mkdir -p "$R/etc" "$R/var/lib" "$R/opt"
chmod -R 0755 "$R"

provision() { bash "$DEPLOY/provision.sh" >"$T/out.log" 2>&1; }

check "fresh provision succeeds" provision
check "atrium user has no login shell" \
    test "$(getent passwd atrium | cut -d: -f7)" = /usr/sbin/nologin
check "/etc/atrium is root:atrium 750" test "$(owner_mode "$R/etc/atrium")" = "root:atrium 750"
check "data dir is atrium 750" test "$(owner_mode "$R/var/lib/atrium")" = "atrium:atrium 750"
check "backups dir is atrium 750" test "$(owner_mode "$R/var/lib/atrium/backups")" = "atrium:atrium 750"
check "hub.env is root 600" test "$(owner_mode "$R/etc/atrium/hub.env")" = "root:root 600"
check "hub.yaml binds the tailnet IP" grep -q '"100.100.1.2:7410"' "$R/etc/atrium/hub.yaml"
check "units installed" test -f "$R/etc/systemd/system/atrium-hub.service"
check "backup timer enabled" grep -q "enable atrium-hub.service atrium-backup.timer" "$MOCK_LOG"

echo "bind: edited by hand" >>"$R/etc/atrium/hub.yaml"
check "re-provision succeeds" provision
check "re-provision keeps hub.yaml" grep -q "edited by hand" "$R/etc/atrium/hub.yaml"

# Regression: a compromised hub (running as atrium, which owns
# /var/lib/atrium) swaps backups/ for a symlink to a root-owned directory,
# e.g. /opt/hermes or /etc/systemd/system. Re-provisioning must not change
# the target's ownership or mode.
victim=$T/victim
mkdir "$victim"
chmod 0700 "$victim"
runuser -u atrium -- rm -rf "$R/var/lib/atrium/backups"
runuser -u atrium -- ln -s "$victim" "$R/var/lib/atrium/backups"
check "re-provision refuses a symlinked backups dir" not provision
check "refusal names the symlink" grep -q "backups is a symlink" "$T/out.log"
check "symlink target keeps root:root 700" test "$(owner_mode "$victim")" = "root:root 700"
runuser -u atrium -- rm "$R/var/lib/atrium/backups"

# Same for a symlink to a root-owned file planted where root writes.
victim_file=$T/victim-file
echo secret >"$victim_file"
chmod 0600 "$victim_file"
mv "$R/etc/atrium/hub.env" "$T/hub.env.saved"
ln -s "$victim_file" "$R/etc/atrium/hub.env"
check "re-provision refuses a symlinked hub.env" not provision
check "symlinked file keeps root:root 600" test "$(owner_mode "$victim_file")" = "root:root 600"
rm "$R/etc/atrium/hub.env"
mv "$T/hub.env.saved" "$R/etc/atrium/hub.env"

check "provision recovers once the symlinks are gone" provision
check "backups dir recreated as atrium" test "$(owner_mode "$R/var/lib/atrium/backups")" = "atrium:atrium 750"

rm -rf "$T"
finish provision
