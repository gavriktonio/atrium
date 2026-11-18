# Restore drill, spring

Twice a year we pretend the cupboard desktop is gone and try to get the
archive back from the offsite snapshots alone.

- Took the old laptop, installed restic, entered the repository password
  from the password manager.
- Listing snapshots worked; picked last night's.
- Pulled back the 2019 holiday album (6 GB) in 40 minutes.
- Checked hashes of twenty random files against the content addresses:
  all matched.
- Problem: the `pg_dump` file was from the night before, not the same
  night. Moved the dump to run before the snapshot.

Next drill: restore the whole thing onto a spare disk, not just one album.
