# Harbor ADR 0002: SQLite for the metadata index

Status: Superseded by [ADR 0005](0005-move-metadata-to-postgres.md) (2026-02-11)

## Context
Every original needs searchable metadata: capture time, camera, GPS
position, album membership and who imported it. The index must be small
and need no administration.

## Decision
- Keep the metadata index in a single SQLite file next to the pool, in WAL
  mode.
- One importer process writes; the web gallery only reads.

## Consequences
- Backups are a file copy.
- If we ever run several import workers in parallel, they will contend for
  the single writer lock.
