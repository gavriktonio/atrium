# Harbor ADR 0005: Move the metadata index to Postgres

Status: Accepted (2026-02-11). Supersedes [ADR 0002](0002-metadata-database.md).

## Context
Since we split imports into four parallel workers (one per phone), they
regularly failed with `SQLITE_BUSY` while another worker held the write
lock. Retrying hid the problem but imports of a holiday took hours.

## Decision
- The metadata index moves to PostgreSQL 16 on the same desktop.
- Each import worker writes in its own transaction; row-level locks replace
  the single file lock.
- The old SQLite file is kept read-only for a year as a fallback.

## Consequences
- One more service to keep running and upgrade.
- Backups use `pg_dump` before the restic run.
