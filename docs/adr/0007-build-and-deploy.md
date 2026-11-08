# 0007: Build, deploy and the write path

Status: Proposed (2026-11-08)

Context: the VPS (`hermes-live`) has 2 vCPU and 3.6 GiB RAM, shared with
Hermes, which must not be disturbed. Compiling Rust there would starve it.

Decisions:
- **Build in CI, not on the VPS.** A tag `v*` builds a static
  `x86_64-unknown-linux-musl` binary on ubuntu-24.04 and publishes it as a
  GitHub release asset with a sha256. musl removes any glibc version coupling
  with the host. `cargo zigbuild` on the Mac is the fallback.
- **Releases as directories plus a symlink.** `/opt/lifehub/releases/<version>`,
  `/opt/lifehub/current` → active. A deploy gates on `--check-config`, then
  switches, restarts and health-checks, rolling back automatically on failure.
  Rollback is a symlink flip.
- **systemd, sandboxed.** One unit as the `lifehub` user, only
  `/var/lib/lifehub` writable, no capabilities, `MemoryMax=256M`,
  `CPUQuota=100%`. No containers: one static binary does not need them, and
  they would cost memory.
- **Secrets via `EnvironmentFile`.** `/etc/lifehub/hub.env`, root:root 0600,
  matches the `*_env` config convention with no code changes. The source of
  truth is a sops+age file on the Mac, outside the repo; the age key never
  reaches the VPS. `LoadCredential` was considered: it hides secrets from
  `/proc/<pid>/environ`, but needs a file-reading code path. That is
  worth revisiting if more surfaces run as `lifehub`.
- **Bind guard in code.** The hub refuses any bind address other than
  loopback or Tailscale ranges, so a config slip cannot expose it publicly.
- **Backups with the online backup API**, from the hub binary itself
  (`lifehub-hub backup`), so the VPS needs no `sqlite3` package and the
  backup uses the same SQLite as the hub. Nightly, newest 14 kept.
- **Outbox and audit log live in `lifehub-store`** (`lifehub_store::outbox`,
  `lifehub_store::audit`, migrations `hub/0001_audit_log`, `hub/0002_outbox`),
  so connectors can enqueue writes without depending on the hub binary.
  Completing an entry writes its audit row in the same transaction.
