# Trailhead ADR 0001: Offline vector maps in MBTiles

Status: Accepted (2025-09-14)

## Context
Trailhead is a route app for hut-to-hut hikers. Above the tree line there
is usually no mobile reception for hours, so the map must work with the
radio off.

## Decision
- Users download regions ahead of a trip as MBTiles files with vector
  tiles, zoom 8 to 15.
- Styles and fonts ship inside the app bundle.
- A region of the Alps is about 300 MB; the app warns before downloading
  over cellular.

## Consequences
- No live traffic or business data on the map; that is fine for trails.
