#!/usr/bin/env bash
# Tests for deploy/provision.sh, in a scratch LIFEHUB_ROOT, as root.
# Creates the real `lifehub` system user. Run via deploy/tests/run.sh.
set -uo pipefail
. "$(dirname "$0")/lib.sh"

new_sandbox
mock systemctl 'echo "systemctl $*" >>"$MOCK_LOG"'
mock systemd-analyze 'exit 0'
mock tailscale 'echo 100.100.1.2'
mock ss 'exit 0'
R=$LIFEHUB_ROOT
mkdir -p "$R/etc" "$R/var/lib" "$R/opt"
chmod -R 0755 "$R"

provision() { bash "$DEPLOY/provision.sh" >"$T/out.log" 2>&1; }

check "fresh provision succeeds" provision
check "lifehub user has no login shell" \
    test "$(getent passwd lifehub | cut -d: -f7)" = /usr/sbin/nologin
check "/etc/lifehub is root:lifehub 750" test "$(owner_mode "$R/etc/lifehub")" = "root:lifehub 750"
check "data dir is lifehub 750" test "$(owner_mode "$R/var/lib/lifehub")" = "lifehub:lifehub 750"
check "backups dir is lifehub 750" test "$(owner_mode "$R/var/lib/lifehub/backups")" = "lifehub:lifehub 750"
check "hub.env is root 600" test "$(owner_mode "$R/etc/lifehub/hub.env")" = "root:root 600"
check "hub.yaml binds the tailnet IP" grep -q '"100.100.1.2:7410"' "$R/etc/lifehub/hub.yaml"
check "units installed" test -f "$R/etc/systemd/system/lifehub-hub.service"
check "backup timer enabled" grep -q "enable lifehub-hub.service lifehub-backup.timer" "$MOCK_LOG"

echo "bind: edited by hand" >>"$R/etc/lifehub/hub.yaml"
check "re-provision succeeds" provision
check "re-provision keeps hub.yaml" grep -q "edited by hand" "$R/etc/lifehub/hub.yaml"

# Regression: a compromised hub (running as lifehub, which owns
# /var/lib/lifehub) swaps backups/ for a symlink to a root-owned directory,
# e.g. /opt/hermes or /etc/systemd/system. Re-provisioning must not change
# the target's ownership or mode.
victim=$T/victim
mkdir "$victim"
chmod 0700 "$victim"
runuser -u lifehub -- rm -rf "$R/var/lib/lifehub/backups"
runuser -u lifehub -- ln -s "$victim" "$R/var/lib/lifehub/backups"
check "re-provision refuses a symlinked backups dir" not provision
check "refusal names the symlink" grep -q "backups is a symlink" "$T/out.log"
check "symlink target keeps root:root 700" test "$(owner_mode "$victim")" = "root:root 700"
runuser -u lifehub -- rm "$R/var/lib/lifehub/backups"

# Same for a symlink to a root-owned file planted where root writes.
victim_file=$T/victim-file
echo secret >"$victim_file"
chmod 0600 "$victim_file"
mv "$R/etc/lifehub/hub.env" "$T/hub.env.saved"
ln -s "$victim_file" "$R/etc/lifehub/hub.env"
check "re-provision refuses a symlinked hub.env" not provision
check "symlinked file keeps root:root 600" test "$(owner_mode "$victim_file")" = "root:root 600"
rm "$R/etc/lifehub/hub.env"
mv "$T/hub.env.saved" "$R/etc/lifehub/hub.env"

check "provision recovers once the symlinks are gone" provision
check "backups dir recreated as lifehub" test "$(owner_mode "$R/var/lib/lifehub/backups")" = "lifehub:lifehub 750"

rm -rf "$T"
finish provision
