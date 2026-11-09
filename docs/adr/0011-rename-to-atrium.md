# 0011: Rename lifehub to Atrium

Status: Accepted (2026-11-09).

## Context
The project was called lifehub. It gets a proper name: **Atrium**, the open
central hall of a house that every room opens onto. That is what the hub is:
one calm place that tasks, notes, captures and knowledge from every other
system open onto.

## Decision
- Everything is renamed: the GitHub repo (`gavriktonio/atrium`), crates
  (`atrium-core`, `atrium-hub`, ...), env vars (`ATRIUM_*`), the VPS user,
  paths and units (`atrium`, `/etc/atrium`, `atrium-hub.service`), the
  database (`atrium.sqlite`), the edge app (`Atrium`, bundle id
  `dev.atrium.edge`, URL scheme `atrium://`) and the agent skill.
- Prose says "Atrium"; identifiers stay lower-case `atrium`.
- What already lives outside the repo keeps working:
  - Notion: the idempotency key property may still be named `lifehub_id`
    (or `lifehub id` / `lifehub key` / `lifehub_key`), and `lifehub-key:`
    body markers still match. New markers are written as `atrium-key:`.
  - Edge app: a hub token under the keychain service `lifehub` is still
    read, and settings and the offline queue under `dev.lifehub.edge` are
    moved to `dev.atrium.edge` on first start.
  - API tokens keep their `lh_` prefix, so issued tokens stay valid.
  - The VPS is moved once with `deploy/migrate-from-lifehub.sh` (user and
    group renamed in place, same uid/gid; directories, database, backups and
    env var names renamed; then `provision.sh`). See [deploy.md](../deploy.md#migrating-from-lifehub-once).

## Consequences
- Releases built before the rename cannot be rolled back to on the VPS:
  they look for `lifehub.sqlite`. The migration removes `current` and
  `previous`, so `rollback` refuses until two atrium releases exist.
- Env var names in a local `hub.env` (and its sops copy) must be renamed
  from `LIFEHUB_*` to `ATRIUM_*` by hand, along with `*_env` fields in
  any local config.
- Old branch names and worktrees that mention lifehub are left as they are.
