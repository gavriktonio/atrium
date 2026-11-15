# 0035: CI on runners on the Mac

Status: Accepted (2026-11-15). Amends [0007](0007-build-and-deploy.md).

## Context
CI ran on GitHub's hosted runners: Ubuntu for the workspace, the docs and
the release builds, macOS for the Tauri app, Ubuntu for the Android APK.
The account ran out of Actions minutes, so nothing was checked or built.
The Mac (Apple silicon, 16 cores) is faster than GitHub's free runners and
is on most of the day.

## Decision
- The workflows run on self-hosted runners on the Mac, registered with the
  repository: two Linux runners in Docker (Ubuntu 24.04, arm64, in a Colima
  VM) labelled `atrium-linux`, and one macOS runner labelled `atrium-mac`,
  a LaunchAgent of the user with its own Rust, Gradle and Android SDK.
- Each job's `runs-on` comes from a repository variable (`RUNNER_LINUX`,
  `RUNNER_MACOS`, `RUNNER_ANDROID`) that defaults to the Mac's runners, so
  going back to GitHub's runners needs no workflow change.
- The Linux runners stay native arm64, not x86_64 under emulation:
  emulation is slower, and Rosetta for Linux VMs may not outlive macOS 27.
  `release.yml` therefore cross-compiles with `cargo-zigbuild` (as the Mac
  already could) and checks the x86_64 binaries under qemu. The Android
  build moves to the macOS runner, since the SDK's build tools have no
  Linux arm64 build.
- The cargo target dir outlives jobs on a runner, and the rust cache only
  runs on GitHub's runners.
- A pre-push hook (`.githooks/pre-push`) runs CI's checks for what a push
  changes, so most failures show up before CI.

## Consequences
- CI only runs while the Mac is awake and logged in; jobs queue otherwise.
- The workspace is tested on Linux arm64; the hub runs on x86_64. The code
  has nothing arch-specific, and release builds are still x86_64.
- Jobs run with the user's rights on the Mac. That is acceptable only
  because the repository is private and only the user and their agents
  push to it; the runners must never serve a public repository.
- Setup and operation: [CI and the runners](../ci.md).
