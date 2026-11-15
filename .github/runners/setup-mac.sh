#!/usr/bin/env bash
# Installs the macOS runner (atrium-mac) in ~/actions-runners/atrium-mac as a
# LaunchAgent of the current user, so it runs while you are logged in
# (docs/ci.md). Rust, Gradle and the Android SDK it uses live in that folder,
# apart from your own. Needs `gh` logged in as a repo admin. Safe to rerun:
# it rewrites the job environment and restarts the runner.
#
#   .github/runners/setup-mac.sh
#   .github/runners/setup-mac.sh --remove   # unregister and delete it
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
repo=$(gh repo view --json nameWithOwner --jq .nameWithOwner)
name=atrium-mac
dir=$HOME/actions-runners/$name

if [[ ${1:-} == --remove ]]; then
    cd "$dir"
    ./svc.sh stop || true
    ./svc.sh uninstall || true
    ./config.sh remove --token "$(gh api -X POST "repos/$repo/actions/runners/remove-token" --jq .token)"
    cd / && rm -rf "$dir"
    echo "removed $name"
    exit 0
fi

mkdir -p "$dir"
cd "$dir"

if [[ ! -f .runner ]]; then
    read -r version asset url digest < <(gh api repos/actions/runner/releases/latest --jq \
        '.tag_name as $v | .assets[] | select(.name | test("osx-arm64-.*\\.tar\\.gz$"))
         | "\($v) \(.name) \(.browser_download_url) \(.digest)"')
    echo "downloading $asset ($version)"
    curl -fsSL -o "$asset" "$url"
    echo "${digest#sha256:}  $asset" | shasum -a 256 -c -
    tar xzf "$asset" && rm "$asset"
    ./config.sh --unattended --replace \
        --url "https://github.com/$repo" \
        --token "$(gh api -X POST "repos/$repo/actions/runners/registration-token" --jq .token)" \
        --name "$name" --labels "$name" --work _work
fi

cp "$here/job-started.sh" .
cat >.env <<EOF
LANG=en_US.UTF-8
CARGO_HOME=$dir/cargo
RUSTUP_HOME=$dir/rustup
CARGO_TARGET_DIR=$dir/target
GRADLE_USER_HOME=$dir/gradle
ANDROID_HOME=$dir/android-sdk
ANDROID_SDK_ROOT=$dir/android-sdk
ACTIONS_RUNNER_HOOK_JOB_STARTED=$dir/job-started.sh
EOF
# Not your ~/.cargo/bin: the jobs install their own rustup into CARGO_HOME.
echo "$dir/cargo/bin:/opt/homebrew/bin:/opt/homebrew/sbin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin" >.path

if ./svc.sh status | grep -q 'not installed'; then ./svc.sh install; fi
./svc.sh stop >/dev/null 2>&1 || true
./svc.sh start
