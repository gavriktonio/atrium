# Harbor ADR 0006: Face grouping stays on the box and is opt-in

Status: Accepted (2026-04-30)

## Context
Family members asked to browse "all photos of grandma". Cloud services do
this well but would see every picture of the children.

## Decision
- Faces are detected and clustered locally on the desktop with an open
  model; no image or embedding ever leaves the house.
- Each family member opts in for their own face; clusters of people who
  did not opt in are discarded, not hidden.
- Names are attached to clusters by hand.

## Consequences
- Clustering the back catalogue takes a weekend of CPU time.
