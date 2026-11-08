# Deploy runbook

How the hub is built, provisioned, deployed, rolled back and backed up on the
VPS `hermes-live`. The decisions behind it are in
[ADR 0007](adr/0007-build-and-deploy.md).

> The VPS also runs Hermes. Nothing here touches `/opt/hermes`, the `hermes`
> user or its services. Every path below belongs to lifehub.

## Layout on the VPS

| Path | Owner, mode | What |
|---|---|---|
| user `lifehub` | system user, `/usr/sbin/nologin`, locked | runs the hub |
| `/etc/lifehub/` | `root:lifehub 0750` | config directory |
| `/etc/lifehub/hub.yaml` | `root:lifehub 0640` | hub config (no secrets) |
| `/etc/lifehub/hub.env` | `root:root 0600` | secrets, read by systemd as root |
| `/etc/lifehub/mappings/`, `projects.yaml` | `root:lifehub 0640` | mapping files (M1) |
| `/var/lib/lifehub/` | `lifehub:lifehub 0750` | home + data, the only writable path |
| `/var/lib/lifehub/lifehub.sqlite` | `lifehub 0640` | database (WAL) |
| `/var/lib/lifehub/backups/` | `lifehub:lifehub 0750` | nightly backups, newest 14 |
| `/opt/lifehub/releases/<version>/lifehub-hub` | `root:root 0755` | installed binaries (newest 5 kept) |
| `/opt/lifehub/current` | symlink | active release |
| `/opt/lifehub/previous` | file | release to roll back to |
| `/usr/local/sbin/lifehub-install-release` | `root 0755` | install / rollback / check helper |
| `/etc/systemd/system/lifehub-hub.service` | | the service |
| `/etc/systemd/system/lifehub-backup.{service,timer}` | | nightly backup at 03:30 (±15 min) |

The hub listens on the VPS tailnet IP, port 7410, e.g. `http://hermes-live:7410/health`
from any tailnet device. It refuses to start on `0.0.0.0`, `::` or any address
outside loopback, `100.64.0.0/10` and `fd7a:115c:a1e0::/48`.

The service is sandboxed (`ProtectSystem=strict`, `ProtectHome=yes`,
`PrivateTmp`, `NoNewPrivileges`, no capabilities, a syscall filter, only
`/var/lib/lifehub` writable) and capped at `MemoryMax=256M` and one vCPU
(`CPUQuota=100%`). Check it with `systemd-analyze security lifehub-hub`.

Everything under `/var/lib/lifehub` is writable by the service, so treat it
as untrusted: provisioning creates and changes it only as `lifehub`, and the
commands below read or write files there with `sudo -u lifehub`, never as
plain root. A symlink in that tree could otherwise redirect a root action to
a file elsewhere, including Hermes's.

## Secrets

The hub reads each secret from the env var named by a `*_env` config field
(`token_env`, `openai_key_env`, ...). On the VPS those variables come from
`/etc/lifehub/hub.env`, an `EnvironmentFile` that only root can read; systemd
loads it before dropping to the `lifehub` user. Format (see
`deploy/hub.env.example`):

```sh
LIFEHUB_NOTION_PERSONAL_TOKEN=ntn_...
LIFEHUB_NOTION_WORK_TOKEN=ntn_...
LIFEHUB_OPENAI_API_KEY=sk-...
```

The source of truth is a sops+age-encrypted copy **on the Mac, outside the
repo**. The age key never leaves the Mac, and the VPS only ever sees the
decrypted file at `/etc/lifehub/hub.env`.

One-time setup on the Mac:

```sh
brew install sops age
mkdir -p ~/.config/sops/age ~/.config/lifehub
age-keygen -o ~/.config/sops/age/keys.txt        # back this key up (password manager)
chmod 600 ~/.config/sops/age/keys.txt
cp deploy/hub.env.example ~/.config/lifehub/hub.env   # fill in real values
sops --encrypt --age "$(age-keygen -y ~/.config/sops/age/keys.txt)" \
     --input-type dotenv --output-type dotenv \
     ~/.config/lifehub/hub.env > ~/.config/lifehub/hub.env.sops
rm ~/.config/lifehub/hub.env
```

Edit later with `sops ~/.config/lifehub/hub.env.sops`. Push to the VPS (this
also restarts the hub if it is running):

```sh
deploy/push-secrets.sh ~/.config/lifehub/hub.env.sops
```

Then confirm that the config and secrets agree:

```sh
ssh -t hermes-live sudo lifehub-install-release check
```

When a new `*_env` field references a secret, add the variable to the sops
file and push it before deploying the release that needs it. Otherwise the
deploy's `--check-config` gate fails and nothing changes.

## Build

The VPS is too small to compile on. Release builds come from CI:

- Push a tag `vX.Y.Z` (matching the workspace `version` in `Cargo.toml`).
  `.github/workflows/release.yml` builds `x86_64-unknown-linux-musl` on
  ubuntu-24.04, checks the binary is static, and publishes a GitHub release
  with `lifehub-hub-x86_64-linux-musl` and its `.sha256`.
- For a test build without a release, run the workflow manually
  (`gh workflow run release.yml --ref <branch>`) and download the artifact.

Local build on the Mac (optional):

```sh
brew install zig && cargo install cargo-zigbuild
rustup target add x86_64-unknown-linux-musl
cargo zigbuild --release --locked --target x86_64-unknown-linux-musl -p lifehub-hub
# -> target/x86_64-unknown-linux-musl/release/lifehub-hub
```

## Provision (once, and after changes to deploy/)

Prerequisites: `ssh hermes-live` works from the Mac, your VPS user has sudo,
and Tailscale is up on the VPS (`tailscale ip -4` prints a `100.x` address).

1. Review `deploy/provision.sh` and the units in `deploy/systemd/`.
2. Check that port 7410 is free: `ssh hermes-live ss -ltnp 'sport = :7410'`.
   If not, change `PORT` in `provision.sh` before the first run.
3. Run it from the Mac:

   ```sh
   deploy/provision-remote.sh            # copies deploy/ to a temp dir, runs sudo provision.sh
   ```

   It is idempotent: it creates the user, directories, an initial
   `/etc/lifehub/hub.yaml` (bind = tailnet IP, `notion: []`) and an empty
   `hub.env`, installs the units and the helper, enables the hub and the
   backup timer, and restarts a running hub only if a unit changed. It never
   overwrites `hub.yaml` or `hub.env`, and it installs no packages. The hub
   does not start until a release is deployed (`ConditionPathExists`).
4. Push secrets (above), and edit `/etc/lifehub/hub.yaml` to add accounts:
   `ssh -t hermes-live sudoedit /etc/lifehub/hub.yaml`.

## Deploy

```sh
deploy/deploy.sh v0.1.0                       # from a GitHub release
deploy/deploy.sh target/x86_64-unknown-linux-musl/release/lifehub-hub   # local build
```

This verifies the checksum, copies the binary to a temp dir on the VPS and
runs `lifehub-install-release install`, which:

1. takes the exclusive lock `/opt/lifehub/install.lock`, so a concurrent
   install or rollback fails fast instead of interleaving, and installs the
   binary to `/opt/lifehub/releases/<version>/` (root-owned) through a
   unique staging dir;
2. runs `--check-config` as `lifehub` with the real config and secrets, and
   stops here if it fails, so the running release keeps going;
3. points `/opt/lifehub/current` at the new release and restarts the unit
   (the old process gets SIGTERM and drains in-flight requests);
4. polls `/health` for 20 s. If the restart fails or the hub never turns
   healthy, it prints the last journal lines, switches back to the previous
   release, restarts that one and exits non-zero.

## Rollback

```sh
ssh -t hermes-live sudo lifehub-install-release list        # * current, < previous
ssh -t hermes-live sudo lifehub-install-release rollback    # to the previous release
ssh -t hermes-live sudo lifehub-install-release rollback v0.1.0
```

Migrations are append-only and forward-only, so rolling back across a release
that added migrations leaves the newer tables in place. Old binaries ignore
tables they do not know. If a migration itself is the problem, restore a
backup (below) taken before the deploy.

## Backups

`lifehub-backup.timer` runs `lifehub-hub backup` nightly at about 03:30. It
uses SQLite's online backup API, so the hub keeps running. Runs are
serialized by a lock on `backups/.lock`. Each one writes into its own
exclusively created `.lifehub-*.partial` file, integrity-checks it, and only
then publishes it as `lifehub-<UTC timestamp>.sqlite` (with a `.N` suffix if
that name is taken, never overwriting). It keeps the newest 14 published
backups. Partial files are never pruned. One only remains if a run was
killed; delete it by hand.

```sh
ssh hermes-live systemctl list-timers lifehub-backup.timer
ssh -t hermes-live sudo systemctl start lifehub-backup.service     # backup now (e.g. before a risky deploy)
ssh -t hermes-live sudo -u lifehub ls -l /var/lib/lifehub/backups
```

Backups stay on the VPS disk. For an off-box copy, pull the newest one to the
Mac:

```sh
ssh hermes-live 'sudo -u lifehub sh -c "cat \$(ls -1 /var/lib/lifehub/backups/lifehub-*.sqlite | tail -n1)"' \
  > ~/lifehub-backups/lifehub-$(date +%F).sqlite
```

## Restore test (monthly, and after changing backups)

Without touching production:

```sh
ssh -t hermes-live sudo -u lifehub /opt/lifehub/current/lifehub-hub verify \
    "$(ssh hermes-live 'sudo -u lifehub sh -c "ls -1 /var/lib/lifehub/backups/lifehub-*.sqlite" | tail -n1')"
# -> ok: ... (N migrations: hub/0001_audit_log, hub/0002_outbox, ...)
```

`verify` opens the file read-only, runs `PRAGMA integrity_check` and lists the
applied migrations. To also boot a hub on it, copy it to the Mac and run
`lifehub-hub` there with a config whose `data_dir` holds the copy as
`lifehub.sqlite` and `bind: 127.0.0.1:7499`, then `curl 127.0.0.1:7499/health`.

## Restore (for real)

```sh
ssh -t hermes-live
sudo systemctl stop lifehub-hub
cd /var/lib/lifehub
sudo -u lifehub sh -c 'mkdir -p broken && mv lifehub.sqlite* broken/'   # keep the bad copy
sudo -u lifehub cp backups/lifehub-<timestamp>.sqlite lifehub.sqlite
sudo -u lifehub /opt/lifehub/current/lifehub-hub verify lifehub.sqlite
sudo systemctl start lifehub-hub
curl -fsS http://$(tailscale ip -4):7410/health
```

Writes queued in the outbox after the backup are lost with it. Check the
audit log and the external systems for writes made since the backup.

## Logs

The hub logs JSON lines to the journal (`LIFEHUB_LOG_FORMAT=json`), one
object per event with `level`, `message`, `target` and fields.

```sh
ssh hermes-live journalctl -u lifehub-hub -f
ssh hermes-live journalctl -u lifehub-hub --since "1 hour ago" -o cat | jq -c 'select(.level != "INFO")'
ssh hermes-live journalctl -u lifehub-backup --since today
```

Your VPS user may need to be in the `adm` or `systemd-journal` group (or use
`sudo`). For more detail, set `Environment=RUST_LOG=debug` with
`sudo systemctl edit lifehub-hub` and restart.

## Tailnet access

The hub binds to the VPS tailnet address (`100.67.16.14:7410`). Host
firewalls allow all of `tailscale0`, but the tailnet's **Tailscale access
policy** only lets peers reach this node (`tag:hermes-server`) on TCP 22, 80,
443 and 8080, so other machines time out on 7410 even though `tailscale ping`
works. Allow it in the admin console (Access controls) with a grant such as:

```json
{ "src": ["autogroup:member"], "dst": ["tag:hermes-server"], "ip": ["tcp:7410"] }
```

## Running hub commands on the VPS

CLI subcommands need the secrets from `hub.env` and must run as `lifehub`:

```sh
sudo sh -c 'set -a; . /etc/lifehub/hub.env; set +a; exec runuser -u lifehub -- \
  /opt/lifehub/current/lifehub-hub --config /etc/lifehub/hub.yaml notion tasks personal'
```

`/etc/lifehub/hub.yaml` marks both `personal` and `work` (TDN-TRL) as
`writable: true`; writes to read-only accounts are refused. The mapped work
databases are XR-IT Development Planning and VOPUS Development Planning
(`/etc/lifehub/mappings/work-*.yaml`). XR-IT `TODOs` is unmapped
(`work-xrit-todos.yaml.disabled`; only `.yaml`/`.yml` files load).

## Capture API (`/v1`)

The edge app talks to `/v1` (ADR 0009). It is off until `hub.api_token_env`
is set. `deploy/enable-capture-api.sh` does all of the following from the
Mac (deploy, token in the Mac keychain and `hub.env`, the `hub:` keys,
restart, registry); by hand:

1. Add `LIFEHUB_API_TOKEN=<openssl rand -hex 32>` to the encrypted `hub.env`
   and push it (`deploy/push-secrets.sh`).
2. In `/etc/lifehub/hub.yaml`, under `hub:`, set `api_token_env:
   LIFEHUB_API_TOKEN`, `me:` (your name as Notion shows it) and `timezone:`.
3. Check what the form will offer, as `lifehub` (see above):
   `lifehub-hub --config /etc/lifehub/hub.yaml registry`. Only mapped task
   databases in `writable: true` accounts are offered. People come from each
   integration's user list, which needs the "read user information"
   capability.
4. Store the same token on the Mac (see `apps/edge/README.md`).

While it runs, the hub refreshes the registry every 30 minutes and sends
queued outbox writes every minute.

For AI guesses the hub needs an `ai:` section pointing at Qwen on the Mac.
The Mac's Ollama listens on localhost only; publish it on the tailnet with
`tailscale serve --bg --tcp 11434 tcp://localhost:11434`, and use the Mac's
tailnet IP (`http://100.64.102.74:11434`) as `ollama_url`, because Ollama
answers 403 to a Host header like `antons-macbook-pro`. The tailnet policy
has a grant from `tag:hermes-server` to the Mac on `tcp:11434` only. While
the Mac sleeps, captures arrive without guesses.

## Clients, tokens and background jobs (M4)

Each client gets its own token with scopes ([ADR 0010](adr/0010-api-access-and-mcp.md),
setup per client in [clients.md](clients.md)). As `lifehub` (see above):

```sh
lifehub-hub --config /etc/lifehub/hub.yaml token create claude-mac \
  --scope tasks:read --scope tasks:write:personal --scope suggestions:write --scope search
lifehub-hub --config /etc/lifehub/hub.yaml token list
lifehub-hub --config /etc/lifehub/hub.yaml token revoke claude-mac
```

The token is printed once. The hub keeps only its SHA-256 hash; revoking
takes effect on the next request. The `hub.api_token_env` token above keeps
working (as `api_token_env`, every scope). The `/v1` API and `/mcp` are
always mounted; without any token they answer 401.

`serve` also runs:

- **Task sync** every 60 s into a local cache (hourly full pass to catch
  deleted or trashed pages). Check it with `lifehub-hub tasks sync` (one
  pass) and `lifehub-hub tasks today`.
- **Knowledge ingest** of the Notion project pages, 30 s after the first
  registry refresh and then every 6 h; embeddings are retried every 15 min
  while the embedders (Mac, PC) are asleep. `lifehub-hub kb stats`,
  `kb search "<query>"`, `kb ingest`. Keyword search works without any
  `kb:` config; vectors need the `kb.embedders` from `config/example.yaml`.

## Troubleshooting

- **Restart loop right after boot**: the tailnet IP is not up yet. The unit
  retries every 5 s; check `systemctl status tailscaled`.
- **`binding 100.x.y.z:7410` fails**: the tailnet IP changed. Fix `hub.bind`
  in `/etc/lifehub/hub.yaml` (`tailscale ip -4`).
- **Killed with `oom-kill`**: it hit `MemoryMax=256M`. Look at
  `systemctl status lifehub-hub` for peak memory before raising it.
- **`Operation not permitted` from a syscall**: the `SystemCallFilter`
  blocked it. Find it with `journalctl -k | grep -i audit` and widen the filter
  in `deploy/systemd/lifehub-hub.service`.
