# Battery drain while tracking (TRL-88)

Notes for TRL-88: testers report the phone at 20 % after six hours of
recording.

- GPS was sampled every second regardless of speed. On foot, one fix every
  5 s loses nothing visible on the map.
- The screen-on map redraws at 60 fps even when nothing moves. Capped it at
  10 fps while recording.
- Background location on Android kept the radio awake for wifi scans.
  Turned those off during a recording.
- Result on the test hike: 9 % per hour down to 4 % per hour.

Still open: barometer polling on older iPhones.
