# Import stalls in October (HB-417)

Working notes while chasing HB-417: imports from Mia's phone hang at about
80 % and the worker log shows nothing for minutes.

- 10-03: reproduced with the September batch. The worker is stuck reading
  one Live Photo pair; the `.mov` half is truncated.
- 10-04: ffprobe on the broken file never returns. Added a 30 s timeout
  around probing; the worker now skips the file and logs it.
- 10-05: the truncated files all came through the messaging app's export,
  not the camera roll. Asked everyone to share originals instead.
- 10-09: no stalls for a week. Leaving HB-417 open until the next holiday
  import goes through.

Follow-up: write the skipped files to a "needs attention" album.
