# ADR-0015: The Kobo user interface is NickelDBus dialogs and NickelMenu entries

## Context

On a Kobo the only feedback was a toast at the start and one with the last output line at the
end, which cuts off after a few feeds. An update takes minutes, and it was all feeds or none.

## Decisions

- **`--kobo-ui` shows one Nickel dialog** through NickelDBus' `qndb`, which the kit already
  required: a row per feed, overall progress, then the results. `run.sh` only starts it.
  - *Not a web page in Kobo's browser*: Nickel opens the browser only after its own connection
    check with kobo.com, and starts a sync.
  - *Not drawing on the framebuffer*: screen and touch drivers differ between models, and Nickel
    would have to be kept from drawing.
- **The dialog is Qt rich text.** The progress bar is a table, because Nickel's own leaves stray
  pixels. The text keeps its number of lines during an update, because a dialog that changes its
  height leaves traces of the old frame.
- **The left button is the harmless one** ("Hide", "Done"): the cross in the corner, and Nickel
  when the device goes to sleep, give the same answer. A hidden update goes on and ends in a toast.
  Starting Feedbook again meanwhile brings the dialog back (`/tmp/feedbook.lock`, `.show`).
- **Single feeds are NickelMenu entries**, written to `.adds/nm/feedbook-feeds` at each start.
  NickelMenu rereads its files when they change. The kit's own entry, `nm/feedbook`, is never
  touched, so users can edit it. The entries are ordinary `--url` runs.
- **`pfmRescanBooks` rather than `pfmRescanBooksFull`**, and only if a book was written. It finds
  new and changed books too (checked on firmware 4.38), but leaves an open book and the dialog alone.
  Only the number of books on the home screen stays as it was, so after the first book of a feed
  the full rescan follows (it counts only books already imported), unless the user is reading.
- **Validators (ETag, Last-Modified) are stored after the articles**, and not at all if some could
  not be downloaded. Otherwise "Stop" or a lost connection would hide those articles: the next
  run would get "not modified". The dialog counts them ("17 new, 3 failed").
- **Books are written to `*.part` and renamed**, since they may be open in the reader.
- **Low priority (`nice`)**: Nickel and Feedbook share one core. In the emulator the dialog
  appeared after 1.2 s instead of 2.2 s.
- `progress.rs` is the only link between the update and the UI: `run`/`pipeline` write it,
  `kobo_ui` reads it. Console output is unchanged.
