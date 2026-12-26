# Running Feedbook on Kobo

Install Feedbook as a NickelMenu item and generate KEPUBs from RSS/Atom feeds directly on-device — no computer needed after setup. Tap a menu item, watch the progress feed by feed, and your reader fills with fresh articles.

## Prerequisites

1. You need **NickelMenu** installed first. It's a launcher that adds custom entries to your Kobo's main menu, which is how you'll trigger Feedbook runs.
    
    a. Install it from here: <https://pgaskin.net/NickelMenu/#install>

    b. Don't proceed until NickelMenu is working (you should see its menu entries in the Kobo UI).

2. Once NickelMenu is installed, also install **NickelDBus**. It's a tool that will be invisible, but that will allow Feedbook to show its progress on screen and trigger a library refresh.

    a. Install it from here: <https://shermp.github.io/NickelDBus/>

## Install

### 1. Download and unpack

Grab `feedbook-kobo-*.zip` from the [Releases page](../../releases) and unpack it. Inside you'll find an `.adds/` folder containing everything pre-assembled:

```
.adds/
  feedbook/
    feedbook          ← the ARM binary
    feedbook.toml     ← default config
    run.sh            ← launcher script
  nm/
    feedbook          ← NickelMenu entry "Update all feeds"
```

### 2. Copy to the Kobo

Connect the Kobo via USB. It mounts as a disk. Drag the `.adds/` folder from the zip onto the root of the Kobo, merging with the existing `.adds/` directory if NickelMenu created one.

**Updating from an earlier version?** Copy everything except `feedbook.toml`, or your own feeds are replaced by the example.

### 3. Edit the config (optional but likely)

Open `.adds/feedbook/feedbook.toml` on the Kobo in a text editor and add the feeds you care about. A minimal starting point is included:

```toml
[defaults]
outfolder       = "/mnt/onboard/_feedbook"
limit           = 20
kobo            = true
max_image_width = 460
dbpath          = "/mnt/onboard/.adds/feedbook"

[[feeds]]
url = "https://hnrss.org/newest?points=100"
```

A few device-specific notes on these defaults:

- `outfolder = "/mnt/onboard/_feedbook"` puts generated files in a collection at the root of the Kobo library.
- `kobo = true` produces `.kepub.epub` so Kobo's enhanced reading features work (stats, precise bookmarks, highlights).
- `dbpath` points at the same folder as the binary so re-runs only fetch new articles.

For the full list of config keys and what they do, see the [main README](README.md#config-keys).

If you edit files on Windows, make sure your editor saves with **Unix (LF) line endings**. CRLF will break `run.sh` on the Kobo. Good editors (VS Code, Notepad++, Sublime) let you set this explicitly.

### 4. Run

Safely eject the Kobo and wait for the library re-scan to finish.

1. Turn on Wi-Fi. If the Kobo isn't connected, Feedbook asks it to connect.
2. Tap the NickelMenu icon (bottom-right of the home screen).
3. Tap **Update all feeds**.

A window lists all your feeds and what each one is doing: how many articles are downloaded, how many were new, or why it failed. Depending on how many feeds and new articles you have, an update takes a few seconds to a couple of minutes.

<p align="center">
  <img src="docs/images/kobo-progress.png" alt="The progress window: one row per feed, a progress bar, and the buttons Hide and Stop" width="380">
  <img src="docs/images/kobo-result.png" alt="The result window: new articles per feed, one feed that timed out, and the buttons Done and Try again" width="380">
</p>

- **Hide** (or the cross) closes the window while the update goes on, so you can keep reading. A short message tells you when it is done. To see the window again, tap the menu item again.
- **Stop** ends the update. Feeds that were already finished keep their new articles.
- When some feeds failed, **Try again** repeats only those.

New books show up in **My Books**. An open book stays open.

#### Updating a single feed

After the first run, the NickelMenu also has an entry for each feed, such as **Update Hacker News**. They follow `feedbook.toml`: if you add, rename or disable feeds, the menu changes with the next run. It lists the first 20 feeds, in the order of the file; short `name`s look best.

<p align="center">
  <img src="docs/images/kobo-menu.png" alt="The NickelMenu with Update all feeds and an entry for each feed" width="380">
</p>

The entries are in `.adds/nm/feedbook-feeds`, which Feedbook overwrites. `.adds/nm/feedbook`, with the entry for all feeds, is yours to edit.

## Troubleshooting

- **Nothing happens when you tap the menu item.** Make sure `run.sh` has Unix line endings and that the binary at `.adds/feedbook/feedbook` is the ARM musl build, not an x86 one. On your computer: `file feedbook` should report `ARM, EABI5`.

- **"Feedbook could not start".** The window says why; usually it is a typo in `feedbook.toml`, with its line number.

- **A feed shows an error.** "No connection" and "Timed out" often pass: tap **Try again**. "HTTP error 404" or "Not a feed" mean that the `url` is wrong or the site has moved its feed. For details, set `log = true` in `[defaults]` and re-run; they are in `feedbook.log` next to the binary.

- **"Feedbook stopped unexpectedly".** Please report this with the number in the message and `feedbook.log`.

- **Nothing appears, but new books arrive.** NickelDBus is missing; see [Prerequisites](#prerequisites).

- **New articles don't show up in the library.** Feedbook asks the Kobo to look for new books, but if the device was mid-sleep it can occasionally miss that. Tap the home screen or reboot the Kobo to force a re-scan.

- **The home or sleep screen shows an old cover.** Feedbook deletes the Kobo's cached cover images of every book it rewrites, so the new cover should appear after the re-scan. With `log = true`, `feedbook.log` says "Cleared cached cover thumbnails" when it did.

- **Cache grows too large.** Feedbook auto-prunes (500 articles per feed, 90-day TTL), so this shouldn't happen in practice. If it does, delete `feedbook.sql` — the next run rebuilds it.
