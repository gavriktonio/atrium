#!/usr/bin/env bash
# Installs, activates and rolls back lifehub hub releases on the VPS.
# deploy/provision.sh installs this as /usr/local/sbin/lifehub-install-release.
# Run as root:
#
#   lifehub-install-release install <binary> [<version>]   install, check config, switch, restart, health-check
#   lifehub-install-release rollback [<version>]           switch back (default: the previous release)
#   lifehub-install-release check                          --check-config with the current release and secrets
#   lifehub-install-release list                           show installed releases
#
# A failed health check after `install` rolls back automatically.
# Set LIFEHUB_SKIP_CHECK=1 to skip the --check-config gate (not recommended).
set -euo pipefail

ROOT=/opt/lifehub
RELEASES=$ROOT/releases
CURRENT=$ROOT/current
PREVIOUS_FILE=$ROOT/previous
CONFIG=/etc/lifehub/hub.yaml
ENV_FILE=/etc/lifehub/hub.env
UNIT=lifehub-hub.service
KEEP_RELEASES=5

die() { echo "error: $*" >&2; exit 1; }
log() { echo "==> $*"; }

[[ $EUID -eq 0 ]] || die "run as root"
[[ -d $RELEASES ]] || die "$RELEASES missing; run deploy/provision.sh first"

current_release() {
    if [[ -L $CURRENT ]]; then basename "$(readlink "$CURRENT")"; fi
}

# Runs a hub binary as the lifehub user with the service's config and secrets.
run_as_hub() {
    systemd-run --quiet --pipe --wait --collect \
        -p User=lifehub -p Group=lifehub \
        -p "EnvironmentFile=-$ENV_FILE" \
        -p ProtectSystem=strict -p ProtectHome=yes -p PrivateTmp=yes -p NoNewPrivileges=yes \
        "$@"
}

check_config() {
    local bin=$1
    if [[ ${LIFEHUB_SKIP_CHECK:-0} == 1 ]]; then
        log "skipping --check-config (LIFEHUB_SKIP_CHECK=1)"
        return
    fi
    log "checking config with $bin"
    run_as_hub "$bin" --config "$CONFIG" --check-config
}

health_url() {
    local bind
    bind=$(awk '/^[[:space:]]*bind:/ { print $2; exit }' "$CONFIG" | tr -d "\"'")
    [[ -n $bind ]] || die "no hub.bind in $CONFIG"
    echo "http://$bind/health"
}

wait_healthy() {
    local url
    url=$(health_url)
    for _ in $(seq 1 20); do
        if curl -fsS --max-time 2 "$url" >/dev/null 2>&1; then
            log "healthy: $url"
            return 0
        fi
        sleep 1
    done
    echo "health check failed: $url" >&2
    journalctl -u "$UNIT" -n 40 --no-pager >&2 || true
    return 1
}

activate() {
    local version=$1
    [[ -x $RELEASES/$version/lifehub-hub ]] || die "release $version not found"
    ln -sfn "releases/$version" "$CURRENT.new"
    mv -T "$CURRENT.new" "$CURRENT"
    log "current -> $version"
    systemctl restart "$UNIT"
}

prune() {
    local current previous
    current=$(current_release)
    previous=$(cat "$PREVIOUS_FILE" 2>/dev/null || true)
    # Newest first; keep KEEP_RELEASES plus whatever is current/previous.
    ls -1t "$RELEASES" | tail -n +$((KEEP_RELEASES + 1)) | while read -r old; do
        [[ $old == "$current" || $old == "$previous" ]] && continue
        log "removing old release $old"
        rm -rf -- "${RELEASES:?}/$old"
    done
}

cmd_install() {
    local src=${1:-} version=${2:-}
    [[ -n $src ]] || die "usage: $0 install <binary> [<version>]"
    [[ -f $src ]] || die "$src not found"

    # Stage first, so the binary only ever runs from a root-owned path and
    # as the lifehub user, never as root.
    local staging=$RELEASES/.staging
    rm -rf -- "$staging"
    install -d -o root -g root -m 0755 "$staging"
    install -o root -g root -m 0755 "$src" "$staging/lifehub-hub"
    local reported
    reported=$(run_as_hub "$staging/lifehub-hub" --version) || die "$src does not run here"
    if [[ -z $version ]]; then
        version="$(awk '{ print $2 }' <<<"$reported")-$(sha256sum "$staging/lifehub-hub" | cut -c1-8)"
    fi
    [[ $version =~ ^[A-Za-z0-9._+-]+$ ]] || die "bad version '$version'"
    [[ $version != "$(current_release)" ]] || die "$version is already current"

    local dir=$RELEASES/$version
    rm -rf -- "$dir"
    mv -T "$staging" "$dir"
    log "installed $dir ($reported)"

    check_config "$dir/lifehub-hub"

    local previous
    previous=$(current_release)
    activate "$version"
    if wait_healthy; then
        [[ -n $previous ]] && echo "$previous" >"$PREVIOUS_FILE"
        prune
        log "deployed $version"
    elif [[ -n $previous ]]; then
        log "rolling back to $previous"
        activate "$previous"
        wait_healthy || true
        die "deploy of $version failed; rolled back to $previous"
    else
        die "deploy of $version failed and there is no previous release"
    fi
}

cmd_rollback() {
    local target=${1:-}
    [[ -n $target ]] || target=$(cat "$PREVIOUS_FILE" 2>/dev/null || true)
    [[ -n $target ]] || die "no previous release recorded; pass a version (see: $0 list)"
    local from
    from=$(current_release)
    activate "$target"
    wait_healthy || die "rolled back to $target but it is not healthy"
    [[ -n $from ]] && echo "$from" >"$PREVIOUS_FILE"
    log "rolled back $from -> $target"
}

cmd_check() {
    [[ -x $CURRENT/lifehub-hub ]] || die "no current release"
    LIFEHUB_SKIP_CHECK=0 check_config "$CURRENT/lifehub-hub"
}

cmd_list() {
    local current previous
    current=$(current_release)
    previous=$(cat "$PREVIOUS_FILE" 2>/dev/null || true)
    ls -1t "$RELEASES" | while read -r r; do
        mark="  "
        [[ $r == "$current" ]] && mark="* "
        [[ $r == "$previous" ]] && mark="< "
        echo "$mark$r"
    done
    echo "(* current, < previous)"
}

case ${1:-} in
    install) shift; cmd_install "$@" ;;
    rollback) shift; cmd_rollback "$@" ;;
    check) cmd_check ;;
    list) cmd_list ;;
    *) sed -n '2,12p' "$0" | sed 's/^# \{0,1\}//'; exit 2 ;;
esac
