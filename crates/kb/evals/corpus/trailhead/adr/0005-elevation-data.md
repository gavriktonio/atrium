# Trailhead ADR 0005: Elevation from a 30 m global DEM

Status: Accepted (2026-01-19)

## Context
The route profile shows ascent, descent and the altitude along the way.
GPS altitude from phones is off by tens of metres.

## Decision
- Altitudes come from a 30-metre global digital elevation model, resampled
  and shipped as terrain tiles with each offline region.
- Ascent is computed after smoothing over a 50 m window, so small bumps do
  not add up.

## Consequences
- Totals match printed guidebooks within about 5 %.
