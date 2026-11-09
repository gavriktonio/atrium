#!/usr/bin/env bash
# Idempotent provisioning of the Atrium hub on the VPS (Ubuntu 24.04, systemd).
# Run as root on the VPS from a copy of deploy/ (deploy/provision-remote.sh
# does that from the Mac). Safe to re-run: it creates what is missing and
# resets owners and modes, but never overwrites hub.yaml or hub.env.
#
# It only touches Atrium's own paths:
#   user/group atrium, /etc/atrium, /var/lib/atrium, /opt/atrium,
#   /usr/local/sbin/atrium-install-release, /etc/systemd/system/atrium-*
# It installs no packages and never touches Hermes (/opt/hermes, the hermes
# user or its services).
#
# /var/lib/atrium is writable by the service, so a compromised hub controls
# everything below it. Root never creates, chowns or chmods anything under it:
# those steps run as atrium (runuser). Paths root does act on must not be
# symlinks, or provisioning stops.
#
# ATRIUM_ROOT prefixes every path, for deploy/tests only.
set -euo pipefail

HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
R=${ATRIUM_ROOT:-}
PORT=7410
UNITS=(atrium-hub.service atrium-backup.service atrium-backup.timer)

die() { echo "error: $*" >&2; exit 1; }
log() { echo "==> $*"; }

# Refuses to act on a path that is a symlink (possible tampering).
not_symlink() {
    local p
    for p in "$@"; do
        [[ ! -L $p ]] || die "$p is a symlink; refusing to continue (check for tampering)"
    done
}

[[ $EUID -eq 0 ]] || die "run as root (sudo $0)"
command -v systemctl >/dev/null || die "systemd is required"
for f in hub.example.yaml install-release.sh "${UNITS[@]/#/systemd/}"; do
    [[ -f $HERE/$f ]] || die "missing $HERE/$f"
done

# 1. System user: no login shell, home /var/lib/atrium.
if id -u atrium >/dev/null 2>&1; then
    log "user atrium exists"
    usermod --home /var/lib/atrium --shell /usr/sbin/nologin atrium
else
    log "creating system user atrium"
    useradd --system --user-group --home-dir /var/lib/atrium --no-create-home \
        --shell /usr/sbin/nologin --comment "atrium hub" atrium
fi
passwd --lock atrium >/dev/null

# 2. Directories. Root-owned parents first, then Atrium's own children as atrium.
not_symlink "$R/etc/atrium" "$R/var/lib/atrium" "$R/opt/atrium" "$R/opt/atrium/releases"
install -d -o root -g atrium -m 0750 "$R/etc/atrium"
install -d -o root -g root -m 0755 "$R/opt/atrium" "$R/opt/atrium/releases"
# /var/lib is root-owned, so /var/lib/atrium itself is safe to set as root.
install -d -o atrium -g atrium -m 0750 "$R/var/lib/atrium"
not_symlink "$R/var/lib/atrium/backups"
runuser -u atrium -- mkdir -p "$R/var/lib/atrium/backups"
runuser -u atrium -- chmod 0750 "$R/var/lib/atrium/backups"

# 3. Config, written once. The bind address is the tailnet IP, or loopback.
not_symlink "$R/etc/atrium/hub.yaml" "$R/etc/atrium/hub.env"
if [[ -e $R/etc/atrium/hub.yaml ]]; then
    log "keeping existing /etc/atrium/hub.yaml"
else
    bind_ip=$(tailscale ip -4 2>/dev/null | head -n1 || true)
    if [[ ! $bind_ip =~ ^100\.[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
        echo "warning: no tailnet IPv4 found; binding to 127.0.0.1 (edit hub.bind later)" >&2
        bind_ip=127.0.0.1
    fi
    log "writing /etc/atrium/hub.yaml (bind $bind_ip:$PORT)"
    sed "s/@BIND_IP@/$bind_ip/" "$HERE/hub.example.yaml" >"$R/etc/atrium/hub.yaml.new"
    mv "$R/etc/atrium/hub.yaml.new" "$R/etc/atrium/hub.yaml"
fi
chown root:atrium "$R/etc/atrium/hub.yaml"
chmod 0640 "$R/etc/atrium/hub.yaml"

# 4. Secrets file: root-only, read by systemd. Filled by deploy/push-secrets.sh.
if [[ ! -e $R/etc/atrium/hub.env ]]; then
    log "creating empty /etc/atrium/hub.env"
    install -o root -g root -m 0600 /dev/null "$R/etc/atrium/hub.env"
fi
chown root:root "$R/etc/atrium/hub.env"
chmod 0600 "$R/etc/atrium/hub.env"

# 5. Release helper and systemd units.
install -d -o root -g root -m 0755 "$R/usr/local/sbin" "$R/etc/systemd/system"
install -o root -g root -m 0755 "$HERE/install-release.sh" "$R/usr/local/sbin/atrium-install-release"
changed=0
for unit in "${UNITS[@]}"; do
    if ! cmp -s "$HERE/systemd/$unit" "$R/etc/systemd/system/$unit"; then
        log "installing $unit"
        install -o root -g root -m 0644 "$HERE/systemd/$unit" "$R/etc/systemd/system/$unit"
        changed=1
    fi
done
systemctl daemon-reload
if command -v systemd-analyze >/dev/null; then
    # Before the first deploy this warns that ExecStart does not exist yet.
    systemd-analyze verify "${UNITS[@]/#/$R/etc/systemd/system/}" ||
        echo "warning: systemd-analyze verify reported problems (see above)" >&2
fi
systemctl enable atrium-hub.service atrium-backup.timer
systemctl start atrium-backup.timer

# 6. Port check: warn if something other than the hub already listens on it.
if command -v ss >/dev/null && ss -Hltnp "sport = :$PORT" | grep -v atrium-hub | grep -q .; then
    echo "warning: something else listens on port $PORT:" >&2
    ss -Hltnp "sport = :$PORT" >&2
fi

# 7. Apply unit changes to a running hub. A first install starts it via deploy.
if [[ -x $R/opt/atrium/current/atrium-hub ]]; then
    if [[ $changed == 1 ]]; then
        log "units changed; restarting atrium-hub if running"
        systemctl try-restart atrium-hub.service
    fi
else
    log "no release installed yet; deploy one with deploy/deploy.sh"
fi

log "provisioned. Status:"
systemctl --no-pager --lines=0 status atrium-hub.service || true
systemctl --no-pager list-timers atrium-backup.timer || true
