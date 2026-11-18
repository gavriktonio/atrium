# Trailhead ADR 0002: Sync routes with last-writer-wins

Status: Superseded by [ADR 0004](0004-crdt-sync.md) (2026-05-03)

## Context
A route can be edited on a phone and on the web planner. Both copies must
end up the same after they reconnect.

## Decision
- Each route is a single document with an `updated_at` timestamp.
- On sync, the copy with the newer timestamp replaces the other one.

## Consequences
- Simple to build and explain.
- If two people in a group edit the same route offline, one person's
  changes are silently lost.
