#!/usr/bin/env bash
# One-time migration of a hub provisioned under the old name `lifehub` to
# atrium (ADR 0010). Run as root on the VPS from a copy of deploy/:
#
#   scp -r deploy hermes-live:/tmp/atrium-deploy
#   ssh -t hermes-live 'sudo bash /tmp/atrium-deploy/migrate-from-lifehub.sh; rm -rf /tmp/atrium-deploy'
#   deploy/deploy.sh <version>        # from the Mac: the first atrium release
#
# It stops the old units, renames the user and group (same uid/gid, so file
# ownership is kept), moves /etc, /var/lib and /opt to their atrium paths,
# renames the database and backups, renames LIFEHUB_* env vars to ATRIUM_*
# in hub.yaml and hub.env, removes the old units and release helper, then
# runs provision.sh. The hub stays down until a release is deployed.
#
# Pre-rename releases are kept under /opt/atrium/releases but cannot be
# rolled back to: they look for lifehub.sqlite. Idempotent; safe to re-run.
set -euo pipefail

HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
OLD_UNITS=(lifehub-hub.service lifehub-backup.service lifehub-backup.timer)

die() { echo "error: $*" >&2; exit 1; }
log() { echo "==> $*"; }

[[ $EUID -eq 0 ]] || die "run as root"
[[ -f $HERE/provision.sh ]] || die "run from a copy of deploy/ (provision.sh missing)"

# 1. Stop the old service and timer.
for unit in lifehub-backup.timer lifehub-hub.service; do
    if systemctl list-unit-files "$unit" >/dev/null 2>&1; then
        log "stopping $unit"
        systemctl disable --now "$unit" || true
    fi
done

# 2. User and group.
if id -u lifehub >/dev/null 2>&1; then
    id -u atrium >/dev/null 2>&1 && die "both users lifehub and atrium exist; resolve by hand"
    log "renaming user lifehub to atrium"
    usermod --login atrium --home /var/lib/atrium --comment "atrium hub" lifehub
fi
if getent group lifehub >/dev/null; then
    log "renaming group lifehub to atrium"
    groupmod --new-name atrium lifehub
fi

# 3. Directories.
for dir in /etc /var/lib /opt; do
    if [[ -d $dir/lifehub && ! -L $dir/lifehub ]]; then
        [[ -e $dir/atrium ]] && die "both $dir/lifehub and $dir/atrium exist; resolve by hand"
        log "moving $dir/lifehub to $dir/atrium"
        mv "$dir/lifehub" "$dir/atrium"
    fi
done

# 4. Database and backups (as the service user: /var/lib/atrium is its own).
if [[ -d /var/lib/atrium ]]; then
    # shellcheck disable=SC2016 # expanded by the inner shell
    runuser -u atrium -- bash -euo pipefail -c '
        cd /var/lib/atrium
        for f in lifehub.sqlite lifehub.sqlite-wal lifehub.sqlite-shm; do
            if [[ -e $f ]]; then
                [[ -e atrium${f#lifehub} ]] && { echo "error: both $f and atrium${f#lifehub} exist" >&2; exit 1; }
                mv -- "$f" "atrium${f#lifehub}"
            fi
        done
        if [[ -d backups ]]; then
            shopt -s nullglob
            for f in backups/lifehub-*.sqlite; do
                n=backups/atrium-${f#backups/lifehub-}
                [[ -e $n ]] || mv -- "$f" "$n"
            done
        fi
    '
    log "renamed the database and backups"
fi

# 5. Config and secrets: paths and env var names.
if [[ -f /etc/atrium/hub.yaml ]]; then
    sed -i -e 's#/var/lib/lifehub#/var/lib/atrium#g' -e 's/LIFEHUB_/ATRIUM_/g' /etc/atrium/hub.yaml
    log "updated /etc/atrium/hub.yaml"
fi
if [[ -f /etc/atrium/hub.env ]]; then
    sed -i -e 's/^\([[:space:]]*\(export[[:space:]]\+\)\?\)LIFEHUB_/\1ATRIUM_/' /etc/atrium/hub.env
    log "updated /etc/atrium/hub.env"
fi
grep -q -i lifehub /etc/atrium/hub.yaml /etc/atrium/hub.env 2>/dev/null &&
    echo "warning: 'lifehub' still appears in /etc/atrium (see above); check by hand" >&2

# 6. Releases: the old binaries are named lifehub-hub, so nothing points at them.
rm -f /opt/atrium/current /opt/atrium/previous

# 7. Old units and helper.
for unit in "${OLD_UNITS[@]}"; do
    rm -f "/etc/systemd/system/$unit"
done
rm -f /usr/local/sbin/lifehub-install-release
systemctl daemon-reload

# 8. New units, helper and permissions.
log "provisioning atrium"
bash "$HERE/provision.sh"
log "migrated. Deploy a release with deploy/deploy.sh to start the hub."
