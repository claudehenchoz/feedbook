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
- **Failures are logged and don't fail the feed**; the EPUB is already written.
- Feeds that are skipped as unchanged keep their thumbnails.
