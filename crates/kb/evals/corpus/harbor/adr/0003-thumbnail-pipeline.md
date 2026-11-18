# Harbor ADR 0003: Thumbnails are rendered lazily with libvips

Status: Accepted (2025-05-20)

## Context
The gallery shows grids of hundreds of photos. Decoding a 24-megapixel HEIC
for each tile is far too slow, and rendering every size at import time
filled the disk with versions nobody looked at.

## Decision
- Downscaled renditions (256 px and 1024 px, WebP) are produced on first
  request with libvips and kept in a cache directory.
- Cache entries unused for 30 days are evicted by a nightly sweep.
- RAW files get a rendition from their embedded JPEG preview only.

## Consequences
- The first scroll through an old album is slower; later ones are instant.
