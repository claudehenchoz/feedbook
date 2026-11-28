# ADR-0012: Performance budget on single-core e-readers

## Context

A cold run (empty cache, 5 feeds × 20 articles × 2 images) should finish in under 30 s on an
old Kobo. There were no measurements, so `scripts/bench-kobo.sh` was added: the armv7 release
binary under qemu, pinned to one CPU with 256 MB, against `examples/bench_server.rs` (60 ms
latency, 2 MB/s shared link). The baseline was 63.8 s, of which 59 s was CPU: the run was
CPU-bound, not network-bound, and two thirds of that CPU was the image crate's filtered resize
(it works on an f32 copy of the image).

| step | cold | warm (5 new/feed) | unchanged |
|---|---|---|---|
| baseline (`2/2/2` concurrency) | 63.8 s | 16.5 s | 0.55 s |
| integer resize, size limits, run-wide decode limit, images off the page throttle, redirects | 40.7 s | 10.6 s | 0.54 s |
| reduced-size JPEG decode, extraction off the polling task, `4/4/2`, cover overlapped | 33.8 s | 8.5 s | 0.47 s |
| fixed-point area-average resize | 24.6 s | 7.1 s | 0.48 s |

These are emulation figures: qemu is not cycle accurate (floating point is penalised more than
on hardware), the mock site has no TLS or HTTP/2, and slow FAT/eMMC writes are not modelled.
Read them as relative, and calibrate against a device run with `--report-times` when possible.

## Decisions

- **CPU jobs are limited run-wide, downloads are not tied to them.** One semaphore (one permit
  per core, created in `main.rs`) covers article extraction and image decoding across all
  feeds; it bounds memory as well, which is why the low-memory concurrency tier could rise from
  `2/2/2` to `4/4/2`. The previous image semaphore was per feed and was held during the download.
- **Images are exempt from the 200 ms per-host gap** (`Http::download_capped`): at most 4 in
  flight per host, like a browser loading a page. Article pages keep the gap. The scope is
  still per feed (P04 is unchanged).
- **Images over 3 MB or 16 MP are skipped** and logged, instead of being buffered and decoded.
- **Wide JPEGs are decoded at 1/2, 1/4 or 1/8 scale** (`jpeg-decoder`, the smallest scale that
  is still at least `max_image_width`), then shrunk with a fixed-point area average in
  `images.rs`. `fast_image_resize` stays out (removed earlier); the image crate's `resize` is
  not used on this path.
- **Redirects are followed** (limit 5). wreq's default is none, so redirecting article links
  were fetched once and cached as failed articles.
- **Extraction and sanitizing run on the blocking pool**, so the task that polls every feed's
  network I/O is not stalled by them.
- **The cover is prepared while articles download** when new articles make a rebuild certain.

## Not done, and why

- Early exit for unchanged feeds: already 0.5 s for five feeds.
- Storing instead of deflating images in the EPUB: `epub_zip_write` is 0.6 s of a cold run.
- A different allocator, SQLite tuning: database work is under 0.1 s per run.
- JPEG encode (6 s of CPU cold) and article extraction (5 s) are now the largest costs;
  grayscale output would roughly halve the former but changes what colour devices show.
