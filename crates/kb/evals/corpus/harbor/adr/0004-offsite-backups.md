# Harbor ADR 0004: Nightly offsite copies with restic

Status: Accepted (2025-06-08)

## Context
The ZFS mirror protects against a failed disk, not against fire, theft or a
burst pipe in the cupboard. A copy must exist outside the flat.

## Decision
- restic snapshots the pool every night at 02:00 to a Backblaze-style
  object storage bucket in another region.
- Retention: 7 daily, 8 weekly, 24 monthly snapshots.
- The repository password lives in the password manager, never on the box.

## Consequences
- About 3 EUR a month in storage.
- A full restore over the home connection takes roughly two days.
