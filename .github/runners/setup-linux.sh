#!/usr/bin/env bash
# Builds the Linux runner image and starts N runner containers (default 2),
# each registered with the repo as atrium-linux-<i> and keeping its state in
# a volume of the same name (docs/ci.md). Needs Docker (Colima) and `gh`
# logged in as a repo admin. Safe to rerun: running containers are replaced
# with ones on the new image and keep their registration.
#
#   .github/runners/setup-linux.sh [count]
#   .github/runners/setup-linux.sh --remove   # unregister and delete them all
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
repo=$(gh repo view --json nameWithOwner --jq .nameWithOwner)
image=atrium-runner-linux
count=${1:-2}

if [[ $count == --remove ]]; then
    for c in $(docker ps -a --format '{{.Names}}' --filter name='^atrium-linux-'); do
        docker rm -f "$c" >/dev/null
        docker volume rm "$c" >/dev/null || true
        id=$(gh api "repos/$repo/actions/runners" --jq ".runners[] | select(.name == \"$c\") | .id")
        [[ -z $id ]] || gh api -X DELETE "repos/$repo/actions/runners/$id"
        echo "removed $c"
    done
    exit 0
fi

docker build -t "$image" -f "$here/linux/Dockerfile" "$here"

for i in $(seq 1 "$count"); do
    name=atrium-linux-$i
    docker rm -f "$name" >/dev/null 2>&1 || true
    # Only a fresh volume needs a registration token (valid for an hour).
    token=
    if ! docker volume inspect "$name" >/dev/null 2>&1; then
        token=$(gh api -X POST "repos/$repo/actions/runners/registration-token" --jq .token)
    fi
    docker run -d --name "$name" --init --restart unless-stopped \
        -v "$name:/home/runner/persist" \
        -e RUNNER_URL="https://github.com/$repo" \
        -e RUNNER_NAME="$name" \
        -e RUNNER_LABELS=atrium-linux \
        -e RUNNER_TOKEN="$token" \
        "$image" >/dev/null
    echo "started $name"
done
