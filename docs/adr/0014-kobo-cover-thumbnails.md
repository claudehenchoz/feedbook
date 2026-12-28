# ADR-0014: Clear Kobo cover thumbnails after a rebuild

## Context

The Kobo firmware renders the covers on the home and sleep screens from thumbnails in
`/mnt/onboard/.kobo-images/<shard>/<shard>/<ImageId> - <kind>.parsed`. They are keyed by the
book's path, and feedbook rewrites the same path, so an old cover can outlive its issue (#10).

## Decisions

- **Delete the book's thumbnails after writing the EPUB**; the firmware renders missing ones
  again. Changing the file name instead would lose the reading position and pile up books.
- **Only on a Kobo** (`/mnt/onboard/.kobo` exists) and only for books on that storage.
- **Derive the `ImageId`, don't look it up.** It is the content ID (`file:///mnt/onboard/…`) with
  `/`, space, `:` and `.` replaced by `_`. This held for every sideloaded book on a device with
  firmware 4.38 and is what calibre does. `KoboReader.sqlite` is in use by the firmware while
  feedbook runs, so it is left alone.
- **Search all shards** rather than compute them. calibre's hash fits every file checked, but no
  book with a non-ASCII name was among them.
- **Then empty Nickel's picture cache with SIGHUP.** Nickel also keeps covers in memory
  (`ImageCache`, keyed by the same `ImageId`), shows those without looking at the files, and even
  renders new files from them. NickelDBus can't clear it, and neither rescan does. In firmware 4.38
  SIGHUP means "low memory threshold reached": 50 ms later Nickel empties the cache and carries on.
  - Only sent if Nickel handles SIGHUP (`SigCgt` in `/proc/<pid>/status`); it would end one that
    doesn't. Such a device shows the old covers until it is restarted.
  - Only sent while Nickel's main thread sleeps, because the handler allocates memory.
- **The home screen keeps its own copies** until the full rescan rebuilds it, see ADR-0015.
- **Failures are logged and don't fail the feed**; the EPUB is already written.
- Feeds that are skipped as unchanged keep their thumbnails.
