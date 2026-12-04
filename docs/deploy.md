# Deploy runbook

How the hub is built, provisioned, deployed, rolled back and backed up on the
VPS `hermes-live`. The decisions behind it are in
[ADR 0007](adr/0007-build-and-deploy.md).

> The VPS also runs Hermes. Every path below belongs to Atrium; Hermes's
> copy of the CLI and skill is updated as
> [Clients](clients.md#hermes-cli-and-skill) says.

## Layout on the VPS

| Path | Owner, mode | What |
|---|---|---|
| user `atrium` | system user, `/usr/sbin/nologin`, locked | runs the hub |
| `/etc/atrium/` | `root:atrium 0750` | config directory |
| `/etc/atrium/hub.yaml` | `root:atrium 0640` | hub config (no secrets) |
| `/etc/atrium/hub.env` | `root:root 0600` | secrets, read by systemd as root |
| `/etc/atrium/mappings/`, `projects.yaml` | `root:atrium 0640` | mapping files (M1) |
| `/var/lib/atrium/` | `atrium:atrium 0750` | home + data, the only writable path |
| `/var/lib/atrium/atrium.sqlite` | `atrium 0640` | database (WAL) |
| `/var/lib/atrium/backups/` | `atrium:atrium 0750` | nightly backups, newest 14 |
| `/opt/atrium/releases/<version>/atrium-hub` | `root:root 0755` | installed binaries (newest 5 kept) |
| `/opt/atrium/current` | symlink | active release |
| `/opt/atrium/previous` | file | release to roll back to |
| `/usr/local/sbin/atrium-install-release` | `root 0755` | install / rollback / check helper |
| `/etc/systemd/system/atrium-hub.service` | | the service |
| `/etc/systemd/system/atrium-backup.{service,timer}` | | nightly backup at 03:30 (±15 min) |

The hub listens on the VPS tailnet IP, port 7410, e.g. `http://hermes-live:7410/health`
from any tailnet device. It refuses to start on `0.0.0.0`, `::` or any address
outside loopback, `100.64.0.0/10` and `fd7a:115c:a1e0::/48`.

The service is sandboxed (`ProtectSystem=strict`, `ProtectHome=yes`,
`PrivateTmp`, `NoNewPrivileges`, no capabilities, a syscall filter, only
`/var/lib/atrium` writable) and capped at `MemoryMax=256M` and one vCPU
(`CPUQuota=100%`). Check it with `systemd-analyze security atrium-hub`.

Everything under `/var/lib/atrium` is writable by the service, so treat it
as untrusted: provisioning creates and changes it only as `atrium`, and the
commands below read or write files there with `sudo -u atrium`, never as
plain root. A symlink in that tree could otherwise redirect a root action to
a file elsewhere, including Hermes's.

### Migrating from lifehub (once)

A VPS provisioned before the rename (ADR 0011) has a `lifehub` user and
`/etc/lifehub`, `/var/lib/lifehub`, `/opt/lifehub`. Move it to the layout
above, then deploy an atrium release:

```sh
scp -r deploy hermes-live:/tmp/atrium-deploy
ssh -t hermes-live 'sudo bash /tmp/atrium-deploy/migrate-from-lifehub.sh; rm -rf /tmp/atrium-deploy'
deploy/deploy.sh <version>
```

The hub is down from the start of the migration until the deploy finishes.
The script keeps uid/gid, so ownership is unchanged; it renames the database
and backups and the `LIFEHUB_*` env vars in `hub.yaml` and `hub.env`. Rename
them in your local `hub.env` / sops file too. Pre-rename releases stay on
disk but cannot be rolled back to.

## Secrets

The hub reads each secret from the env var named by a `*_env` config field
(`token_env`, `openai_key_env`, ...). On the VPS those variables come from
`/etc/atrium/hub.env`, an `EnvironmentFile` that only root can read; systemd
loads it before dropping to the `atrium` user. Format (see
`deploy/hub.env.example`):

```sh
ATRIUM_NOTION_PERSONAL_TOKEN=ntn_...
ATRIUM_NOTION_WORK_TOKEN=ntn_...
ATRIUM_OPENAI_API_KEY=sk-...
ATRIUM_GOOGLE_PERSONAL_KEY=eyJ0eXBlIjoic2VydmljZV9hY2NvdW50Ii...   # base64 of the JSON key
```

The source of truth is a sops+age-encrypted copy **on the Mac, outside the
repo**. The age key never leaves the Mac, and the VPS only ever sees the
decrypted file at `/etc/atrium/hub.env`.

One-time setup on the Mac:

```sh
brew install sops age
mkdir -p ~/.config/sops/age ~/.config/atrium
age-keygen -o ~/.config/sops/age/keys.txt        # back this key up (password manager)
chmod 600 ~/.config/sops/age/keys.txt
cp deploy/hub.env.example ~/.config/atrium/hub.env   # fill in real values
sops --encrypt --age "$(age-keygen -y ~/.config/sops/age/keys.txt)" \
     --input-type dotenv --output-type dotenv \
     ~/.config/atrium/hub.env > ~/.config/atrium/hub.env.sops
rm ~/.config/atrium/hub.env
```

Edit later with `sops ~/.config/atrium/hub.env.sops`. Push to the VPS (this
also restarts the hub if it is running):

```sh
deploy/push-secrets.sh ~/.config/atrium/hub.env.sops
```

Then confirm that the config and secrets agree:

```sh
ssh -t hermes-live sudo atrium-install-release check
```

When a new `*_env` field references a secret, add the variable to the sops
file and push it before deploying the release that needs it. Otherwise the
deploy's `--check-config` gate fails and nothing changes.

## Build

The VPS is too small to compile on. Release builds come from CI:

- Push a tag `vX.Y.Z` (matching the workspace `version` in `Cargo.toml`).
  `.github/workflows/release.yml` builds `x86_64-unknown-linux-musl` with
  cargo-zigbuild on the Mac's Linux runner ([CI and the runners](ci.md)),
  checks the binary is static, and publishes a GitHub release
  with `atrium-hub-x86_64-linux-musl`, the `atrium` CLI and the
  Discord bot (`atrium-discord-x86_64-linux-musl`), each with a `.sha256`.
- For a test build without a release, run the workflow manually
  (`gh workflow run release.yml --ref <branch>`) and download the artifact.

Local build on the Mac (optional):

```sh
brew install zig && cargo install cargo-zigbuild
rustup target add x86_64-unknown-linux-musl
cargo zigbuild --release --locked --target x86_64-unknown-linux-musl -p atrium-hub
# -> target/x86_64-unknown-linux-musl/release/atrium-hub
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
   `/etc/atrium/hub.yaml` (bind = tailnet IP, `notion: []`) and an empty
   `hub.env`, installs the units and the helper, enables the hub and the
   backup timer, and restarts a running hub only if a unit changed. It never
   overwrites `hub.yaml` or `hub.env`, and it installs no packages. The hub
   does not start until a release is deployed (`ConditionPathExists`).
4. Push secrets (above), and edit `/etc/atrium/hub.yaml` to add accounts:
   `ssh -t hermes-live sudoedit /etc/atrium/hub.yaml`.

## Deploy

```sh
deploy/deploy.sh v0.1.0                       # from a GitHub release
deploy/deploy.sh target/x86_64-unknown-linux-musl/release/atrium-hub   # local build
```

This verifies the checksum, copies the binary to a temp dir on the VPS and
runs `atrium-install-release install`, which:

1. takes the exclusive lock `/opt/atrium/install.lock`, so a concurrent
   install or rollback fails fast instead of interleaving, and installs the
   binary to `/opt/atrium/releases/<version>/` (root-owned) through a
   unique staging dir;
2. runs `--check-config` as `atrium` with the real config, secrets and
   mapping files, and stops here if it fails, so the running release keeps going;
3. points `/opt/atrium/current` at the new release and restarts the unit
   (the old process gets SIGTERM and drains in-flight requests);
4. polls `/health` for 20 s. If the restart fails or the hub never turns
   healthy, it prints the last journal lines, switches back to the previous
   release, restarts that one and exits non-zero.

## Rollback

```sh
ssh -t hermes-live sudo atrium-install-release list        # * current, < previous
ssh -t hermes-live sudo atrium-install-release rollback    # to the previous release
ssh -t hermes-live sudo atrium-install-release rollback v0.1.0
```

Migrations are append-only and forward-only, so rolling back across a release
that added migrations leaves the newer tables in place. Old binaries ignore
tables they do not know. If a migration itself is the problem, restore a
backup (below) taken before the deploy.

## Backups

`atrium-backup.timer` runs `atrium-hub backup` nightly at about 03:30. It
uses SQLite's online backup API, so the hub keeps running. Runs are
serialized by a lock on `backups/.lock`. Each one writes into its own
exclusively created `.atrium-*.partial` file, integrity-checks it, and only
then publishes it as `atrium-<UTC timestamp>.sqlite` (with a `.N` suffix if
that name is taken, never overwriting). It keeps the newest 14 published
backups. Partial files are never pruned. One only remains if a run was
killed; delete it by hand.

```sh
ssh hermes-live systemctl list-timers atrium-backup.timer
ssh -t hermes-live sudo systemctl start atrium-backup.service     # backup now (e.g. before a risky deploy)
ssh -t hermes-live sudo -u atrium ls -l /var/lib/atrium/backups
```

Backups stay on the VPS disk. For an off-box copy, pull the newest one to the
Mac:

```sh
ssh hermes-live 'sudo -u atrium sh -c "cat \$(ls -1 /var/lib/atrium/backups/atrium-*.sqlite | tail -n1)"' \
  > ~/atrium-backups/atrium-$(date +%F).sqlite
```

## Restore test (monthly, and after changing backups)

Without touching production:

```sh
ssh -t hermes-live sudo -u atrium /opt/atrium/current/atrium-hub verify \
    "$(ssh hermes-live 'sudo -u atrium sh -c "ls -1 /var/lib/atrium/backups/atrium-*.sqlite" | tail -n1')"
# -> ok: ... (N migrations: hub/0001_audit_log, hub/0002_outbox, ...)
```

`verify` opens the file read-only, runs `PRAGMA integrity_check` and lists the
applied migrations. To also boot a hub on it, copy it to the Mac and run
`atrium-hub` there with a config whose `data_dir` holds the copy as
`atrium.sqlite` and `bind: 127.0.0.1:7499`, then `curl 127.0.0.1:7499/health`.

## Restore (for real)

```sh
ssh -t hermes-live
sudo systemctl stop atrium-hub
cd /var/lib/atrium
sudo -u atrium sh -c 'mkdir -p broken && mv atrium.sqlite* broken/'   # keep the bad copy
sudo -u atrium cp backups/atrium-<timestamp>.sqlite atrium.sqlite
sudo -u atrium /opt/atrium/current/atrium-hub verify atrium.sqlite
sudo systemctl start atrium-hub
curl -fsS http://$(tailscale ip -4):7410/health
```

Writes queued in the outbox after the backup are lost with it. Check the
audit log and the external systems for writes made since the backup.

Task keys ([ADR 0015](adr/0015-task-keys.md)) come back with the backup.
Tasks created since the backup get the next free numbers again as they
sync, which may differ from the numbers they had. A key written down since
the backup, in a note or a chat, may then name another task: check it
against the title.

## Logs

The hub logs JSON lines to the journal (`ATRIUM_LOG_FORMAT=json`), one
object per event with `level`, `message`, `target` and fields.

```sh
ssh hermes-live journalctl -u atrium-hub -f
ssh hermes-live journalctl -u atrium-hub --since "1 hour ago" -o cat | jq -c 'select(.level != "INFO")'
ssh hermes-live journalctl -u atrium-backup --since today
```

Your VPS user may need to be in the `adm` or `systemd-journal` group (or use
`sudo`). For more detail, set `Environment=RUST_LOG=debug` with
`sudo systemctl edit atrium-hub` and restart.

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

CLI subcommands need the secrets from `hub.env` and must run as `atrium`:

```sh
sudo sh -c 'set -a; . /etc/atrium/hub.env; set +a; exec runuser -u atrium -- \
  /opt/atrium/current/atrium-hub --config /etc/atrium/hub.yaml notion tasks personal'
```

`/etc/atrium/hub.yaml` marks both `personal` and `work` (TDN-TRL) as
`writable: true`; writes to read-only accounts are refused. The mapped work
databases are XR-IT Development Planning and VOPUS Development Planning
(`/etc/atrium/mappings/work-*.yaml`). XR-IT `TODOs` is unmapped
(`work-xrit-todos.yaml.disabled`; only `.yaml`/`.yml` files load).

## Task mappings

Each mapped task database has a file in `/etc/atrium/mappings/`. Draft a
new one with `atrium-hub notion draft-mapping <account> <data_source_id>`
and review it before saving. The personal Tasks v2 database also maps its
size and sub-items ([ADR 0022](adr/0022-task-sizes-and-subtasks.md)); add
these lines under `fields:` (the drafts include them when the database has
the properties):

```yaml
  size:     { property: "Size", values: { "Quick": quick, "Session": session, "Feature": feature } }
  parent:   { property: "Parent item" }
  subtasks: { property: "Sub-items" }
```

Tasks v2 also maps its dependencies ([ADR 0028](adr/0028-task-dependencies.md)),
and the XR-IT and VOPUS databases map theirs, `Depends on` / `Precursor to`:

```yaml
  # Tasks v2
  blocked_by: { property: "Blocked by" }
  blocking:   { property: "Blocking" }
  # XR-IT and VOPUS Development Planning
  blocked_by: { property: "Depends on" }
  blocking:   { property: "Precursor to" }
```

Tasks v2 also names its `Waiting On` text property
([ADR 0032](adr/0032-blocked-tasks-in-the-app.md)), so the app shows it with
the tasks a task waits for instead of as an ordinary Detail:

```yaml
  waiting_on: { property: "Waiting On" }
```

Restart the hub (or wait for the next registry refresh). Tasks already
cached pick up the new fields when they or a task they depend on next
change, or at the next full sync, which runs hourly; `atrium-hub tasks
sync` and a restart are incremental and do not force one.

## Capture API (`/v1`)

The edge app talks to `/v1` (ADR 0009). It is off until `hub.api_token_env`
is set. `deploy/enable-capture-api.sh` does all of the following from the
Mac (deploy, token in the Mac keychain and `hub.env`, the `hub:` keys,
restart, registry); by hand:

1. Add `ATRIUM_API_TOKEN=<openssl rand -hex 32>` to the encrypted `hub.env`
   and push it (`deploy/push-secrets.sh`).
2. In `/etc/atrium/hub.yaml`, under `hub:`, set `api_token_env:
   ATRIUM_API_TOKEN`, `me:` (your name as Notion shows it) and `timezone:`.
3. Check what the form will offer, as `atrium` (see above):
   `atrium-hub --config /etc/atrium/hub.yaml registry`. Only mapped task
   databases in `writable: true` accounts are offered. People come from each
   integration's user list, which needs the "read user information"
   capability.
4. Store the same token on the Mac (see `apps/edge/README.md`).

While it runs, the hub refreshes the registry every 30 minutes and sends
queued outbox writes every minute.

### AI on the Mac
For AI guesses and email classification the hub needs an `ai:` section
pointing at Qwen on the Mac. The Mac's Ollama listens on localhost only,
and it is never published itself: Ollama takes no token, and whoever
reaches its port could also create, copy, delete or pull models, for
example replace the Qwen that local chats with shell tools run. The Atrium
app instead runs a gate on `127.0.0.1:11435` (`ollama_gate` in
`edge.yaml`) that passes on only `GET /api/tags`, `GET /api/ps`, `POST
/api/chat` and `POST /api/embed`, and refuses anything from a web page.
Publish the gate on the tailnet (this replaces a mapping that published
Ollama itself):

```sh
tailscale serve --bg --tcp 11434 tcp://localhost:11435
```

Use the Mac's tailnet IP (`http://100.64.102.74:11434`) as `ollama_url`:
the gate, like Ollama, answers 403 to a Host header that is a name, such
as `antons-macbook-pro`. The tailnet policy has a grant from
`tag:hermes-server` to the Mac on `tcp:11434` only. While the Mac sleeps
or the app is closed, captures arrive without guesses and email waits.

## Clients, tokens and background jobs (M4)

Each client gets its own token with scopes ([ADR 0010](adr/0010-api-access-and-mcp.md),
setup per client in [clients.md](clients.md)). As `atrium` (see above):

```sh
atrium-hub --config /etc/atrium/hub.yaml token create agents-mac \
  --scope tasks:read --scope tasks:write:personal --scope tasks:write:work \
  --scope suggestions:write --scope search
atrium-hub --config /etc/atrium/hub.yaml token list
atrium-hub --config /etc/atrium/hub.yaml token revoke agents-mac
```

The token is printed once. The hub keeps only its SHA-256 hash; revoking
takes effect on the next request. The `hub.api_token_env` token above keeps
working (as `api_token_env`, every scope). The `/v1` API and `/mcp` are
always mounted; without any token they answer 401.

`serve` also runs:

- **Calendars** every 60 s: Notion calendars into the meeting cache, shown
  Google calendars every 5 min, then the projection to Google (checked
  against the calendar every 6 h) and queued calendar writes. See
  [Google Calendar](#google-calendar) and `atrium-hub calendar status`.

- **Task sync** every 60 s into a local cache (hourly full pass to catch
  deleted or trashed pages). Check it with `atrium-hub tasks sync` (one
  pass) and `atrium-hub tasks today`.
- **Knowledge ingest** of the Notion project pages, 30 s after the first
  registry refresh and then every 6 h; embeddings are retried every 15 min
  while the embedders (Mac, PC) are asleep. `atrium-hub kb stats`,
  `kb search "<query>"`, `kb ingest`. Keyword search works without any
  `kb:` config; vectors need the `kb.embedders` from `config/example.yaml`.

## Google Calendar

Calendars ([ADR 0016](adr/0016-calendars-and-google-projection.md),
[how they work](components/calendar.md)) need a Google service account,
a calendar for the projection, and mappings for the Notion calendars. Once:

1. **Service account.** In the [Google Cloud console](https://console.cloud.google.com/),
   create a project (e.g. `atrium`), enable the **Google Calendar API**,
   then *IAM & Admin → Service accounts → Create*. No roles are needed.
   Open it, *Keys → Add key → JSON*, and download the key.
2. **The key as a secret.** Add it to the sops file as one line of base64
   (raw JSON works too, but its quotes are awkward in an env file):
   `printf 'ATRIUM_GOOGLE_PERSONAL_KEY=%s\n' "$(base64 < key.json | tr -d '\n')"`.
   Push it with `deploy/push-secrets.sh`, then delete the downloaded key.
3. **The projection calendar.** In Google Calendar, create a calendar for
   it (e.g. "Atrium"). In its settings, *Share with specific people* → the
   service account's address (`…@….iam.gserviceaccount.com`) with *Make
   changes to events*. Copy its *Calendar ID* (`…@group.calendar.google.com`).
4. **Your own calendar** (to see it in the app, and add personal entries):
   share it with the service account too, with *Make changes to events*
   (or *See all event details* for read-only). Its id is your address.
5. **Config** in `/etc/atrium/hub.yaml` (see `config/example.yaml`): a
   `google:` account with `credentials_env`, `writable: true`, `show:` (your
   address, `writable: true` to add entries from Atrium) and `projection:`
   (the calendar id from step 3; `kinds` default `[meeting]`). Set
   `writable: true` on the `work` Notion account so TRL Calendar takes
   writes.
6. **Mappings.** Draft one per Notion calendar, review it (especially the
   `kind` values) and save it next to the task mappings:
   `atrium-hub notion draft-mapping work <data_source_id> > /etc/atrium/mappings/work-trl-calendar.yaml`
   (`notion discover work` lists the calendars and their ids).
7. **Check and start.** `atrium-hub --check-config`, restart the hub, then
   `atrium-hub calendar sync` and `atrium-hub calendar status`. The first
   projection runs within a minute; `atrium-hub calendar project --check`
   runs one by hand.
8. **Tokens.** Give existing tokens the calendar scopes:
   `atrium-hub token grant pixel --scope meetings:read --scope meetings:write:personal --scope meetings:write:work`
   (and `agents-mac`, `hermes`). Update the app first: builds from before
   calendars ignore the new scopes, newer ones show the Calendar.

## Shared calendars

Recurring series and calendar connections
([ADR 0039](adr/0039-shared-calendars.md), [how they work](components/calendar.md#recurring-series))
need the Google setup above, a writable work account, and two Notion
databases. Once:

1. **Recurring events database.** In the work workspace (e.g. next to TRL
   Calendar), create a database with: a title, `When` (date), `Repeat`
   (select: Daily, Weekdays, Weekly, Every 2 weeks, Monthly, Monthly on
   the weekday, Yearly), `Until` (date), `Atrium` (text), and the
   calendar's own properties to copy, with the same names and types
   (`Type`, `Project`, the people property). Optional: `Every` (number),
   `On` (multi-select of week days), `Rule` (text). Share it with the
   integration.
2. **Link the calendar to it.** In TRL Calendar, add a relation property
   (e.g. `Series`) to the Recurring events database. Optional, but then
   occurrences link to their series.
3. **Calendar connections database.** Same workspace: a title, `Person`
   (people), `Provider` (select: Google, Link), `Calendar` (text),
   `Projects` (multi-select with the project names, or a relation to the
   project pages), `People` (people), `Kinds` (multi-select: Meeting, Time
   off, Deadline, Other), `Access` (select: Read only, Read and write),
   `Link` (URL) and `Atrium` (text). Share it with the integration.
4. **Config.** Add `calendars:` to `/etc/atrium/hub.yaml` (see
   `config/example.yaml`): `series` (the Recurring events data source and
   TRL Calendar), `connections` (the Calendar connections data source, the
   calendars it may send, and `google:` the account whose service account
   writes), and `feeds`. `atrium-hub notion discover work` lists the data
   source ids. Run `atrium-hub --check-config`, then restart the hub.
5. **Subscribe links.** The feed listener faces the internet on port 443
   (free on the VPS; Hermes's Caddy has 80) with its own Let's Encrypt
   certificate:
   ```yaml
   feeds:
     bind: 0.0.0.0:443
     public_url: https://91-92-109-86.sslip.io
     tls: { acme_domain: 91-92-109-86.sslip.io, acme_contact: you@example.org }
   ```
   `sslip.io` names resolve to the IP they spell, so no DNS is needed; a
   real domain pointing at the VPS works the same. Install the unit from
   this release (`deploy/provision-remote.sh`): it grants the hub
   `CAP_NET_BIND_SERVICE` for port 443 and nothing else. The first
   certificate arrives within a minute of the restart (the journal says
   "certificate"); state is kept in `/var/lib/atrium/acme`. Try
   `acme_staging: true` first if you are changing names. The provider's
   firewall must let TCP 443 in. The hub's own port stays tailnet-only.
6. **Check.** `atrium-hub calendar sync`, then `atrium-hub calendar status`
   lists the connections and series with any problems; each row's
   `Atrium` text says the same in Notion.

For each person who wants a Google calendar: they create a calendar (e.g.
"TRL"), share it with the service account's address (*Make changes to
events*), and add a row with its *Calendar ID*. Within a minute the row's
`Atrium` text says whether it works.

## Gmail

The personal mailbox is read on the hub through the Gmail API, as you,
read-only ([email](components/email.md)). New mail is announced through a
Pub/Sub **pull** subscription, so the hub needs no public endpoint and
the Mac can be off. Once:

1. **Google Cloud project.** In the [Google Cloud console](https://console.cloud.google.com/)
   (the `atrium` project from the calendars works), enable the **Gmail
   API** and the **Cloud Pub/Sub API**.
2. **Consent screen.** *Google Auth Platform → Branding*: an app name
   ("Atrium") and your address. *Audience*: External, then **Publish
   app** so it is *In production*. While it is in Testing, Google expires
   refresh tokens after seven days. Google doesn't verify a personal app;
   at sign-in you click past "Google hasn't verified this app".
   *Data access*: add `gmail.readonly` and `pubsub`.
3. **OAuth client.** *Clients → Create client → Desktop app*. Keep the
   client id and secret.
4. **Topic and subscription.** *Pub/Sub → Topics → Create topic*
   `gmail`, without a default subscription. In the topic's *Permissions*,
   add the principal `gmail-api-push@system.gserviceaccount.com` with the
   role **Pub/Sub Publisher**: that is how Gmail posts to it. Then
   *Subscriptions → Create*: `atrium-hub` on that topic, delivery
   **Pull**, retention 1 day.
5. **Sign in** on the Mac (it opens a browser), as the Gmail account to
   read:
   ```sh
   export ATRIUM_GMAIL_CLIENT_ID=<client id> ATRIUM_GMAIL_CLIENT_SECRET=<secret>
   cargo run -p atrium-hub -- gmail sign-in
   ```
   It prints the refresh token on stdout.
6. **Secrets.** Add `ATRIUM_GMAIL_CLIENT_ID`, `ATRIUM_GMAIL_CLIENT_SECRET`
   and `ATRIUM_GMAIL_REFRESH_TOKEN` to the sops file and push them with
   `deploy/push-secrets.sh`.
7. **Config** in `/etc/atrium/hub.yaml` (see `config/example.yaml`): a
   `gmail:` account `personal` with the three `_env` names, `topic:
   projects/<project>/topics/gmail` and `subscription:
   projects/<project>/subscriptions/atrium-hub`. Without `topic` and
   `subscription` the hub polls every 3 minutes instead. `calendar` (a
   writable calendar ref from `atrium-hub calendar status`) lets proposed
   meetings become calendar entries; without it they become tasks.
   Classification needs the `ai:` section's `ollama_url` (the Mac), and
   the models pulled there: `ollama pull qwen3.5:4b-mxfp8` and
   `qwen3-embedding:0.6b` next to the 27b (`ai.email_*_model` change them).
8. **Check and start.** `atrium-hub --check-config`, then `atrium-hub
   gmail sync` reads the last two days of the inbox (`backfill_days`) and
   sets up the watch. Restart the hub; `atrium-hub gmail status` shows
   the address, the cursor, the watch's expiry and the last error.
9. **Tokens.** The app and agents read mail with `messages:read`:
   `atrium-hub token grant pixel --scope messages:read:personal` (and the
   Mac's app token).

To sign in again (a revoked token, `invalid_grant` in `gmail status`),
repeat steps 5 and 6. To stop reading mail, remove the `gmail:` account
and revoke Atrium at [myaccount.google.com/permissions](https://myaccount.google.com/permissions).

## Time tracking

Toggl entries are mirrored into three Notion databases
([ADR 0026](adr/0026-time-tracking-from-toggl.md),
[how it works](components/time-tracking.md)). Once:

1. **The token.** Add `ATRIUM_TOGGL_TOKEN=<token>` to the hub's secrets.
   The token is under Toggl's *Profile settings → API Token*; it is the
   same token Hermes used.
2. **Config** in `/etc/atrium/hub.yaml`: a `time_tracking:` section with the
   Toggl workspace id, `notion_account: personal` and the ids of the
   *Time Tracking Entries*, *Projects* and *Summaries* databases (see
   `config/example.yaml`). Add it together with a release that knows the
   section: an older hub refuses a config with fields it does not know.
3. **Check first.** `atrium-hub time sync --dry-run` lists every write a
   run would send. Right after a switch from another sync it should plan
   none, or only a few.
4. **Start.** Restart the hub. The first run starts a minute later, and
   every 30 minutes after that. `atrium-hub time status` shows the last
   run, and the journal has one `time tracking synced` line per run.

## Discord bot

The work Discord bot ([Discord bot](components/discord.md),
[ADR 0040](adr/0040-work-discord-bot.md)) runs next to the hub as its own
user, `atrium-discord`, and only connects out: to Discord, to OpenAI
through Codex, and to the hub on the tailnet IP.

| Path | Owner, mode | What |
|---|---|---|
| user `atrium-discord` | system user, `/usr/sbin/nologin` | runs the bot |
| `/etc/atrium-discord/discord.yaml` | `root:atrium-discord 0640` | config (no secrets) |
| `/etc/atrium-discord/discord.env` | `root:root 0600` | the Discord and hub tokens |
| `/var/lib/atrium-discord/` | `atrium-discord 0750` | home: Codex's login and threads (`.codex/`), `discord.sqlite`, `model-catalog.json`, `work/` |
| `/opt/atrium-discord/releases/<version>/` | `root:root 0755` | `atrium-discord` and the `atrium` CLI |
| `/opt/atrium-discord/current` | symlink | the active release |
| `/opt/atrium-discord/codex/codex` | `root:root 0755` | the Codex CLI, one pinned version |
| `/etc/systemd/system/atrium-discord.service` | | the service |

1. **The Discord application.** In the
   [developer portal](https://discord.com/developers/applications): New
   Application ("Atrium"). Under **Bot**: reset and copy the token, untick
   **Public Bot** (only you can add it to servers), and turn on **Message
   Content Intent**. Add it to the work server with
   `https://discord.com/oauth2/authorize?client_id=<application id>&scope=bot&permissions=309237713984`
   (View Channels, Send Messages, Send Messages in Threads, Create Public
   Threads, Read Message History, Add Reactions). For the ids, turn on
   Discord's Settings → Advanced → Developer Mode, then right-click the
   server, and yourself, → Copy ID.
2. **The hub token**, work scopes only (as `atrium`, see
   [Running hub commands](#running-hub-commands-on-the-vps)):
   ```sh
   atrium-hub --config /etc/atrium/hub.yaml token create discord-work \
     --scope tasks:read:work --scope tasks:write:work \
     --scope meetings:read:work --scope meetings:write:work --scope search
   ```
   Optionally, a second token for your own DM with the bot, which then
   reaches every account ([ADR 0043](adr/0043-owner-dm-access.md)):
   ```sh
   atrium-hub --config /etc/atrium/hub.yaml token create discord-owner \
     --scope tasks:read --scope tasks:write:personal --scope tasks:write:work \
     --scope tasks:write:pixengine --scope meetings:read \
     --scope meetings:write:personal --scope meetings:write:work \
     --scope meetings:write:pixengine --scope search
   ```
3. **The user and folders:**
   ```sh
   sudo useradd --system --home-dir /var/lib/atrium-discord --create-home \
     --shell /usr/sbin/nologin atrium-discord
   sudo chmod 0750 /var/lib/atrium-discord
   sudo install -d -o root -g atrium-discord -m 0750 /etc/atrium-discord
   sudo install -d -o root -g root -m 0755 /opt/atrium-discord/releases /opt/atrium-discord/codex
   ```
4. **Codex.** Download `codex-x86_64-unknown-linux-musl.tar.gz` of one
   release from [openai/codex](https://github.com/openai/codex/releases),
   check it against the release's checksum, unpack it and install it as
   `/opt/atrium-discord/codex/codex` (`root:root 0755`). The bot runs it as
   `codex app-server` with every tool of Codex's own off, so no other Codex
   binary is needed. Pick `agent.model` from
   `codex debug models` (step 6). Then sign in
   with your ChatGPT account, as the bot's user; it prints a code to enter
   at the URL it shows:
   ```sh
   sudo -u atrium-discord env HOME=/var/lib/atrium-discord \
     /opt/atrium-discord/codex/codex login --device-auth
   ```
   The app-server also reads the bot user's own
   `/var/lib/atrium-discord/.codex/config.toml`: leave it empty (no MCP
   servers, profiles or features), so the flags the bot passes are all
   there is.
   Before moving to a new Codex version, compare its `codex features list`
   with `DISABLED_FEATURES` in
   [`apps/discord/src/codex.rs`](../apps/discord/src/codex.rs) (a new tool
   feature must be added there), then run step 7: `check` fails if the
   model reports any tool besides `atrium` and `request_user_input`.
5. **The binaries and the unit**, built on the Mac (see [Build](#build))
   and uploaded to a fresh folder, so nothing left in `/tmp` is ever
   installed. Run each block only if the one before succeeded:
   ```sh
   cargo zigbuild --release --locked --target x86_64-unknown-linux-musl -p atrium-discord -p atrium-cli
   out=target/x86_64-unknown-linux-musl/release
   (cd "$out" && shasum -a 256 atrium-discord atrium) > /tmp/atrium-discord.sha256
   cp deploy/systemd/atrium-discord.service /tmp/
   dir=$(ssh hermes-live mktemp -d) && echo "$dir"
   scp "$out/atrium-discord" "$out/atrium" /tmp/atrium-discord.sha256 \
     /tmp/atrium-discord.service "hermes-live:$dir/"
   ```
   ```sh
   ssh -t hermes-live "cd $dir && sha256sum -c atrium-discord.sha256 &&
     v=\$(./atrium-discord --version | cut -d' ' -f2)-\$(sha256sum atrium-discord | cut -c1-8) &&
     sudo install -d -m 0755 /opt/atrium-discord/releases/\$v &&
     sudo install -m 0755 atrium-discord atrium /opt/atrium-discord/releases/\$v/ &&
     sudo install -m 0644 atrium-discord.service /etc/systemd/system/ &&
     sudo ln -sfn releases/\$v /opt/atrium-discord/current && cd && rm -r $dir"
   ```
   Each build gets its own release folder (version and checksum), so
   `current` only ever points at files that passed the check.
6. **Config and secrets.** Copy
   [`deploy/discord.example.yaml`](../deploy/discord.example.yaml) to
   `/etc/atrium-discord/discord.yaml` (`root:atrium-discord 0640`) and fill
   in the server id, your user id and `discord.people`. Then
   `sudo install -m 0600 /dev/null /etc/atrium-discord/discord.env` and
   `sudoedit` it:
   ```sh
   ATRIUM_DISCORD_TOKEN=<the bot token from step 1>
   ATRIUM_TOKEN=<the discord-work token from step 2>
   ATRIUM_OWNER_TOKEN=<the discord-owner token from step 2, if you made one>
   ```
   Without the owner token, remove `atrium.owner_token_env` from the
   config, or `check` fails on the missing variable.
7. **Check**, as the service would run:
   ```sh
   sudo systemd-run --pty --quiet --collect -p User=atrium-discord \
     -p EnvironmentFile=/etc/atrium-discord/discord.env -E HOME=/var/lib/atrium-discord \
     /opt/atrium-discord/current/atrium-discord check
   sudo systemd-run --pty --quiet --collect -p User=atrium-discord \
     -p EnvironmentFile=/etc/atrium-discord/discord.env -E HOME=/var/lib/atrium-discord \
     /opt/atrium-discord/current/atrium-discord ask "What's on today?"
   ```
   `check` starts Codex with the patched catalog and the permission
   profile, and asks the model which tools it has. `ask` runs one answer
   as you in a DM (with the owner token, if set; `ask --server` uses the
   work token), without Discord, and prints every CLI call it made (deletes are
   listed, never run). Both run without the service's sandbox, so they
   check Codex, the CLI and the hub, not the unit: step 8 does that. If
   Codex fails to start with the permission profile on Linux, set
   `agent.restrict_files: false` and say so in an issue: the model has no
   file tools either way.
8. **Start** (the unit was installed in step 5):
   ```sh
   sudo systemctl daemon-reload && sudo systemctl enable --now atrium-discord
   journalctl -u atrium-discord -f
   ```
   A `connected` line with the bot's name means it is online. Mention it
   in a channel and ask what's on today: an `answered` line in the journal
   means Codex works inside the sandbox too. `systemd-analyze security
   atrium-discord` shows the sandbox.

Who may DM it: `atrium-discord dm list`, `dm approve <user id>`,
`dm deny <user id>` (as above, with `systemd-run`), or the buttons it
sends you. To update, repeat step 5 and `sudo systemctl restart
atrium-discord`; to roll back, point `current` at an older folder in
`releases/` and restart. To stop it reaching the hub, revoke
`discord-work` (and `discord-owner`); revoking only `discord-owner` cuts
your DM back to nothing but leaves the server working.

## Troubleshooting

- **A calendar shows an error in `calendar status`**: `403`/`404` from
  Google means it is not shared with the service account (or the id is
  wrong); a mapping error means the Notion calendar's properties changed.
- **Edits to your own calendar fail with `google API 403: Forbidden`**, or
  it shows read-only though `writable: true`: it is shared with the
  service account with *See all event details*. Change that to *Make
  changes to events* in the calendar's sharing settings; the next sync
  (within five minutes) makes it writable.
- **The projection is refused** ("refused to delete N of M"): a mapping or
  the projection config changed so that most entries no longer qualify.
  Fix it, or run `atrium-hub calendar project --allow-deletes` if it is
  meant.

- **Restart loop right after boot**: the tailnet IP is not up yet. The unit
  retries every 5 s; check `systemctl status tailscaled`.
- **`binding 100.x.y.z:7410` fails**: the tailnet IP changed. Fix `hub.bind`
  in `/etc/atrium/hub.yaml` (`tailscale ip -4`).
- **Killed with `oom-kill`**: it hit `MemoryMax=256M`. Look at
  `systemctl status atrium-hub` for peak memory before raising it.
- **The Discord bot answers "Sorry, that didn't work"**: `journalctl -u
  atrium-discord` has the error (`answer failed`). It says "sign-in has
  expired": sign Codex in again (step 4). "usage limit": the ChatGPT plan's
  limit is used up; it comes back on its own. "used a tool it must not
  have": a Codex update added a tool; switch it off in `DISABLED_FEATURES`
  (or the catalog patch in `codex.rs`), or go back to the pinned version.
  "is not in Codex's catalog": the model in `agent.model` was retired; pick
  another from `codex debug models`.
- **`Operation not permitted` from a syscall**: the `SystemCallFilter`
  blocked it. Find it with `journalctl -k | grep -i audit` and widen the filter
  in `deploy/systemd/atrium-hub.service`.

## Related

- [Hub](components/hub.md): what runs inside the service
- [Connecting clients](clients.md): tokens and MCP registration per client
- [Discord bot](components/discord.md): the work Discord bot
