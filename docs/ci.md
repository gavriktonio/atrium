# CI and the runners

The GitHub workflows in `.github/workflows/` run on runners on the Mac,
not on GitHub's machines ([ADR 0035](adr/0035-self-hosted-runners.md)).
GitHub still starts the jobs, shows the checks on PRs and keeps the
artifacts. A git hook runs the same checks before a push.

| | |
|---|---|
| Linux runners | `atrium-linux-1` and `-2`: Docker containers (Ubuntu 24.04, arm64) in a Colima VM; `ci.yml`, `docs.yml`, `release.yml` |
| macOS runner | `atrium-mac`: a LaunchAgent of your user in `~/actions-runners/atrium-mac`; `edge.yml`, `android.yml` |
| When they run | Colima and the LaunchAgent start at login. Jobs wait in the queue while the Mac sleeps or is logged out |
| Pre-push hook | `.githooks/pre-push`, on once per clone: `git config core.hooksPath .githooks` |
| Code | `.github/runners/` (image, setup scripts, job hook), `.githooks/pre-push` |

```mermaid
flowchart LR
  GH[GitHub: push or PR] -->|job for atrium-linux| L1[atrium-linux-1]
  GH -->|job for atrium-linux| L2[atrium-linux-2]
  GH -->|job for atrium-mac| M[atrium-mac]
  subgraph Mac
    subgraph Colima VM
      L1
      L2
    end
    M
  end
  L1 & L2 & M -->|logs, checks, artifacts| GH
```

## Set up (once per Mac)

Needs `gh` logged in as the repo's owner.

```sh
brew install colima docker
colima start --vm-type vz --cpu 8 --memory 16 --disk 100   # creates the VM
colima stop && brew services start colima                  # and starts it at login
.github/runners/setup-linux.sh       # builds the image, starts atrium-linux-1 and -2
.github/runners/setup-mac.sh         # installs atrium-mac as a LaunchAgent
git config core.hooksPath .githooks  # the pre-push hook
```

`gh api repos/gavriktonio/atrium/actions/runners --jq '.runners[] | .name + " " + .status'`
lists the runners and whether they are online.

## How the runners work

- Each Linux runner keeps its registration, work dir, tool cache, Rust and
  cargo target dir in a Docker volume of its own name. Rebuilding the image
  (`setup-linux.sh` again) replaces the containers and keeps the volumes.
- The macOS runner keeps its own Rust, Gradle and Android SDK in its folder
  (`.env` there); it does not use your `~/.cargo`, `~/.rustup` or
  `~/.gradle`.
- Debug builds carry line tables only (`[profile.dev]` in `Cargo.toml`),
  which keeps file:line in backtraces at a fraction of full debug info's size.
- The cargo target dir outlives jobs, so builds are incremental and
  `Swatinem/rust-cache` only runs on GitHub's runners. Before every job,
  `job-started.sh` empties it once it passes 40 GB.
- `release.yml` cross-compiles with `cargo-zigbuild`, since the Linux
  runners are arm64, and runs the x86_64 binaries' checks under qemu.
- `android.yml` runs on the Mac: the Android SDK's build tools have no
  Linux arm64 build.
- The runners update themselves. GitHub removes a runner that has been
  offline for 14 days; run its setup script again, after
  `setup-linux.sh --remove` for the Linux ones.

## Back to GitHub's runners

Each job reads its runner from a repository variable, so switching back is
one command per variable, with no workflow change:

```sh
gh variable set RUNNER_LINUX   --body '"ubuntu-24.04"'
gh variable set RUNNER_MACOS   --body '"macos-latest"'
gh variable set RUNNER_ANDROID --body '"ubuntu-24.04"'
```

`gh variable delete <name>` returns to the Mac's runners.

## Safety

A job runs whatever the branch's workflow says, as you on the Mac
(`atrium-mac`) or in a container (`atrium-linux-*`). That is fine for this
repository because it is private and only you and your agents push to it.
Never attach these runners to a public repository: a pull request from a
fork could run code on the Mac.

## The pre-push hook

`.githooks/pre-push` runs the checks from [AGENTS.md](../AGENTS.md#rules)
for what a push changes:

| Push changes | Checks |
|---|---|
| Anything but docs, Markdown, `.github/` and `.githooks/` (the API spec counts) | `cargo fmt --check`, `cargo clippy -D warnings`, `cargo test`, the whole workspace (without `atrium-edge` on Linux) |
| `docs/`, `README.md`, `AGENTS.md` | `mdbook build docs`, `lychee --offline` |
| `apps/edge/ui/`, `docs/api/openapi.json` | `tsc` and the `api.d.ts` check from `ci.yml` |
| `deploy/` | `shellcheck` (the deploy tests need Linux and root, so they stay in CI) |

Before the Rust checks it runs `cargo clean` once `target/` passes 25 GB
(`ATRIUM_TARGET_MAX_GB`), since stale builds pile up there; the next build is
then a full one. It also unsets the `GIT_*` variables git sets for hooks
(`GIT_DIR`, `GIT_INDEX_FILE` and the like), so tests that run git in temp
dirs can't act on the repository being pushed (the edge app's commands
drop them as well). It checks the working tree, so commit or stash first. `git push --no-verify`
skips it; `.githooks/pre-push </dev/null` runs every check by hand.
