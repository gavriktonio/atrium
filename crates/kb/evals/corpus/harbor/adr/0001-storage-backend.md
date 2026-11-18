# Harbor ADR 0001: Originals live on a local ZFS pool

Status: Accepted (2025-03-02)

## Context
Harbor is the family photo archive. It receives originals from four phones
and two cameras, about 40 GB a year. We want bit-rot protection and cheap
snapshots without paying for a NAS appliance.

## Decision
- Originals are written once to a mirrored ZFS pool (`tank/harbor`) on the
  old desktop in the hallway cupboard.
- Files are content-addressed: the path is the BLAKE3 hash of the bytes.
- A scrub runs on the first Sunday of every month.

## Consequences
- Duplicates are free: the same file imported twice is stored once.
- The desktop must stay on; if it dies, the mirror's second disk still has
  everything.
