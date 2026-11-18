# Trailhead ADR 0004: Merge route edits with a CRDT (Automerge)

Status: Accepted (2026-05-03). Supersedes [ADR 0002](0002-sync-last-writer-wins.md).

## Context
Groups plan trips together and often edit the same route on two phones
while offline in a hut. With last-writer-wins one person's waypoints
disappeared, and beta testers reported it as the worst bug.

## Decision
- Routes are Automerge documents. Every waypoint, note and segment is a
  separate entry in the document, so concurrent changes combine instead of
  overwriting each other.
- The server only relays and stores change sets; it never resolves
  conflicts itself.

## Consequences
- Documents grow with history; we compact them after 90 days.
