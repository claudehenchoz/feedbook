use std::collections::HashMap;
use std::io::Cursor;
use image::{DynamicImage, ImageFormat};
use regex::Regex;
use sha1::{Digest, Sha1};
use tokio::sync::Semaphore;
use tracing::Instrument as _;
use crate::log::LogSink;
use crate::model::ProcessedImage;
use crate::profile::{self, ImagePath};
use crate::http::Http;

pub fn url_sha1(url: &str) -> String {
    let mut hasher = Sha1::new();
    hasher.update(url.as_bytes());
    hex::encode(hasher.finalize())
}

/// An `<img>` reference found in an article's sanitized XHTML.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageRef {
    /// The `src` attribute exactly as written in the HTML (entity-encoded);
    /// used to rewrite the tag at EPUB build time.
    pub src: String,
    /// Absolute, entity-decoded http(s) URL; what gets downloaded.
    pub url: String,
}

impl ImageRef {
    /// Cache/EPUB key for this image (SHA-1 of the absolute URL).
    pub fn key(&self) -> String {
        url_sha1(&self.url)
    }
}

/// Extracts downloadable image references from sanitized XHTML.
/// Ammonia always double-quotes attributes, so we can rely on `src="..."`.
pub fn image_refs(html: &str, article_url: &str) -> Vec<ImageRef> {
    static IMG_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let re = IMG_RE.get_or_init(|| {
        Regex::new(r#"(?i)<img\b[^>]*?\bsrc="([^"]*)""#).unwrap()
    });

    let base = match url::Url::parse(article_url) {
        Ok(u) => u,
        Err(_) => return vec![],
    };

    re.captures_iter(html)
        .filter_map(|cap| {
            let raw = cap[1].to_string();
            if raw.is_empty() {
                return None;
            }
            // Skip inline data URIs — nothing to download
            if raw.starts_with("data:") {
                return None;
            }

            // Decode HTML entities in the src value before URL parsing.
            // Sanitized XHTML uses `&amp;` inside attribute values (correct for XHTML),
            // but the HTTP client needs the actual `&` in query strings. Without this,
            // requests go out with literal `&amp;` and servers return 404s or garbage
            // that fails to decode as an image.
            let decoded = decode_html_entities(&raw);

            // Resolve to absolute URL
            let abs = if let Ok(parsed) = url::Url::parse(&decoded) {
                // Already absolute — only allow http/https
                if parsed.scheme() != "http" && parsed.scheme() != "https" {
                    return None;
                }
                parsed.to_string()
            } else {
                // Try to resolve as relative
                match base.join(&decoded) {
                    Ok(resolved) => {
                        if resolved.scheme() != "http" && resolved.scheme() != "https" {
                            return None;
                        }
                        resolved.to_string()
                    }
                    Err(_) => return None,
                }
            };
            Some(ImageRef { src: raw, url: abs })
        })
        .collect()
}

/// Decodes the small set of HTML entities that appear in XHTML attribute values.
/// Ammonia's output only ever produces these five, so handling them is sufficient.
fn decode_html_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string(); // fast path: nothing to decode
    }
    s.replace("&amp;", "&")
     .replace("&lt;", "<")
     .replace("&gt;", ">")
     .replace("&quot;", "\"")
     .replace("&#39;", "'")
     .replace("&apos;", "'")
}

/// Rewrites `<img src="raw_src">` references using the provided map.
/// Keys are the raw `src` attribute values captured from HTML.
/// Values are the local EPUB-relative paths (e.g. `"images/sha1hex.jpeg"`).
pub fn rewrite_img_srcs(html: &str, src_to_filename: &HashMap<String, String>) -> String {
    if src_to_filename.is_empty() {
        return html.to_string();
    }

    static IMG_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let re = IMG_RE.get_or_init(|| {
        Regex::new(r#"(?i)(<img\b[^>]*?\bsrc=")([^"]*)"#).unwrap()
    });

    re.replace_all(html, |caps: &regex::Captures| {
        let prefix = &caps[1]; // `<img ... src="`
        let raw_src = &caps[2];
        if let Some(local) = src_to_filename.get(raw_src) {
            format!("{}{}", prefix, local)
        } else {
            caps[0].to_string()
        }
    })
    .into_owned()
}

/// Removes `<img>` tags whose `src` is still an external http/https URL.
/// Called after `rewrite_img_srcs` to drop any images that were not
/// successfully downloaded — including those whose URLs were mangled
/// by dom_smoothie's lazy-image unwrapping — preventing EPUBCHECK
/// `href-not-in-manifest` errors.
pub fn strip_external_imgs(html: &str) -> String {
    static IMG_TAG_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    static EXT_SRC_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    static HAS_SRC_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();

    let tag_re = IMG_TAG_RE.get_or_init(|| {
        // Matches complete self-closing <img ... /> tags (XHTML output from fixup_xhtml)
        Regex::new(r#"(?i)<img\b[^>]*/>"#).unwrap()
    });
    
    let ext_src_re = EXT_SRC_RE.get_or_init(|| {
        Regex::new(r#"(?i)\bsrc="https?://"#).unwrap()
    });

    let has_src_re = HAS_SRC_RE.get_or_init(|| {
        Regex::new(r#"(?i)\bsrc="#).unwrap()
    });

    tag_re.replace_all(html, |caps: &regex::Captures| {
        let tag = &caps[0];
        
        // 1. Drop the tag if it has an external URL that wasn't embedded
        if ext_src_re.is_match(tag) {
            return String::new();
        }
        
        // 2. Drop the tag if it is completely missing a src attribute
        if !has_src_re.is_match(tag) {
            return String::new();
        }

        // 3. Otherwise, it's a valid local image — keep it
        tag.to_string()
    })
    .into_owned()
}

/// Largest image body downloaded; anything bigger is skipped.
const MAX_IMAGE_BYTES: usize = 3 * 1024 * 1024;

/// Largest image decoded (width × height); anything bigger is skipped. A
/// decoded pixel takes 3–4 bytes, so this bounds one decode to about 64 MB.
const MAX_IMAGE_PIXELS: u64 = 16_000_000;

/// Decodes a JPEG at the smallest built-in scale (1/8, 1/4, 1/2 or 1) that is
/// still at least `min_width` wide, which skips most of the inverse-DCT and
/// colour-conversion work for images that will be shrunk anyway. `None` for
/// anything this path does not handle (CMYK, 16-bit, corrupt data); the caller
/// then falls back to the general decoder.
fn decode_jpeg_scaled(bytes: &[u8], min_width: u32) -> Option<DynamicImage> {
    use jpeg_decoder::PixelFormat;
    let mut decoder = jpeg_decoder::Decoder::new(bytes);
    // The scale is chosen as soon as either axis is large enough, so ask for
    // an unreachable height to make the width decide.
    let (w, h) = decoder.scale(u16::try_from(min_width).ok()?, u16::MAX).ok()?;
    let pixels = decoder.decode().ok()?;
    let (w, h) = (u32::from(w), u32::from(h));
    match decoder.info()?.pixel_format {
        PixelFormat::RGB24 => image::RgbImage::from_raw(w, h, pixels).map(DynamicImage::from),
        PixelFormat::L8 => image::GrayImage::from_raw(w, h, pixels).map(DynamicImage::from),
        PixelFormat::L16 | PixelFormat::CMYK32 => None,
    }
}

/// Downloads one image and processes it for embedding. The transfer is limited
/// per host by `Http::download_capped`; decoding and re-encoding take a permit
/// from `cpu_sem`, which bounds that CPU- and memory-heavy work across the
/// whole run. Failures are reported through `log` and yield `None`.
const WEIGHT_BITS: u32 = 12;

/// For each of `dst` output samples along one axis: the first source sample it
/// covers and the fixed-point share (summing to `1 << WEIGHT_BITS`) of each
/// source sample in its area average. Requires `0 < dst <= src`.
fn area_weights(src: u32, dst: u32) -> Vec<(usize, Vec<u32>)> {
    let (src, dst) = (u64::from(src), u64::from(dst));
    let one = 1u64 << WEIGHT_BITS;
    (0..dst)
        .map(|i| {
            // In units of 1/dst source samples, output i spans [i*src, (i+1)*src).
            let (lo, hi) = (i * src, (i + 1) * src);
            let (first, last) = (lo / dst, (hi - 1) / dst);
            let mut weights: Vec<u32> = (first..=last)
                .map(|j| {
                    let overlap = hi.min((j + 1) * dst) - lo.max(j * dst);
                    (overlap * one / src) as u32
                })
                .collect();
            // Give the rounding remainder to the largest share so flat areas stay flat.
            let missing = one as u32 - weights.iter().sum::<u32>();
            if let Some(largest) = weights.iter_mut().max_by_key(|w| **w) {
                *largest += missing;
            }
            (first as usize, weights)
        })
        .collect()
}

/// Area-average downscale of interleaved 8-bit pixels, in integer arithmetic.
/// Two separable passes: rows first (whole-row sums, which vectorize), then
/// columns on the already reduced rows. Requires `dw <= sw`, `dh <= sh` and at
/// most 4 channels.
fn shrink_pixels(src: &[u8], sw: u32, sh: u32, channels: usize, dw: u32, dh: u32) -> Vec<u8> {
    let round = 1u32 << (WEIGHT_BITS - 1);
    let y_weights = area_weights(sh, dh);
    let x_weights = area_weights(sw, dw);
    let (sw, dw, dh) = (sw as usize, dw as usize, dh as usize);

    let src_stride = sw * channels;
    let mut out = vec![0u8; dw * dh * channels];
    let mut sums = vec![0u32; src_stride];
    let mut flattened = vec![0u8; src_stride];
    for ((first_row, row_weights), out_row) in y_weights.iter().zip(out.chunks_exact_mut(dw * channels)) {
        sums.fill(round);
        for (w, row) in row_weights.iter().zip(src[first_row * src_stride..].chunks_exact(src_stride)) {
            for (sum, v) in sums.iter_mut().zip(row) {
                *sum += w * u32::from(*v);
            }
        }
        for (value, sum) in flattened.iter_mut().zip(&sums) {
            *value = (sum >> WEIGHT_BITS) as u8;
        }

        for ((first, weights), px) in x_weights.iter().zip(out_row.chunks_exact_mut(channels)) {
            let mut acc = [round; 4];
            let window = &flattened[first * channels..(first + weights.len()) * channels];
            for (w, source_px) in weights.iter().zip(window.chunks_exact(channels)) {
                for (sum, v) in acc.iter_mut().zip(source_px) {
                    *sum += w * u32::from(*v);
                }
            }
            for (value, sum) in px.iter_mut().zip(acc) {
                *value = (sum >> WEIGHT_BITS) as u8;
            }
        }
    }
    out
}

/// Shrinks `img` to exactly `w`×`h`. RGB8/RGBA8 (everything the slow path
/// produces) take the integer path; the image crate's filtered `resize` works
/// in f32, which is several times slower on CPUs without fast floating point.
fn shrink(img: DynamicImage, w: u32, h: u32) -> DynamicImage {
    let resized = match &img {
        DynamicImage::ImageRgb8(buf) =>
            image::RgbImage::from_raw(w, h, shrink_pixels(buf.as_raw(), buf.width(), buf.height(), 3, w, h))
                .map(DynamicImage::from),
        DynamicImage::ImageRgba8(buf) =>
            image::RgbaImage::from_raw(w, h, shrink_pixels(buf.as_raw(), buf.width(), buf.height(), 4, w, h))
                .map(DynamicImage::from),
        _ => None,
    };
    resized.unwrap_or_else(|| img.thumbnail_exact(w, h))
}

pub async fn download_image(
    http:       &Http,
    abs_url:    String,
    max_width:  u32,
    cpu_sem:    &Semaphore,
    log:        LogSink,
) -> Option<ProcessedImage> {
    let span = tracing::info_span!("http_fetch", url = %abs_url);
    let bytes = match http.download_capped(&abs_url, MAX_IMAGE_BYTES).instrument(span).await {
        Ok(b) => b,
        Err(e) => {
            log.println(&format!("Image fetch error ({}): {}", abs_url, e));
            return None;
        }
    };

    let sha1 = url_sha1(&abs_url);

    let sem_t = std::time::Instant::now();
    let _permit = cpu_sem.acquire().await.unwrap();
    profile::record_sem_wait(sem_t.elapsed());

    // CPU-intensive work: decode, resize, encode
    tokio::task::spawn_blocking(move || {
        process_image_bytes(bytes, &abs_url, &sha1, max_width, &log)
    })
    .await
    .ok()
    .and_then(|r| r)
}

fn is_svg(bytes: &[u8], url: &str) -> bool {
    let url_lower = url.to_lowercase();
    if url_lower.ends_with(".svg") || url_lower.contains(".svg?") {
        return true;
    }
    // Check first 256 bytes for SVG content markers
    let prefix = &bytes[..bytes.len().min(256)];
    let prefix_str = std::str::from_utf8(prefix).unwrap_or("");
    prefix_str.contains("<svg") || (prefix_str.contains("<?xml") && prefix_str.contains("<svg"))
}

fn process_image_bytes(
    bytes: Vec<u8>,
    abs_url: &str,
    sha1: &str,
    max_width: u32,
    log: &LogSink,
) -> Option<ProcessedImage> {
    // Handle SVGs: store as-is without decode/resize
    if is_svg(&bytes, abs_url) {
        profile::record_image_path(ImagePath::Fast);
        let filename = format!("images/{}.svg", sha1);
        return Some(ProcessedImage {
            url_sha1:     sha1.to_string(),
            original_url: abs_url.to_string(),
            filename,
            data: bytes,
        });
    }

    // Read just the header to learn format + dimensions.
    if let Ok(reader) = image::ImageReader::new(Cursor::new(&bytes)).with_guessed_format() {
        let format = reader.format();
        if let Ok((w, h)) = reader.into_dimensions() {
            if u64::from(w) * u64::from(h) > MAX_IMAGE_PIXELS {
                log.println(&format!("Image too large ({}): {}x{}, skipped", abs_url, w, h));
                return None;
            }
            // Fast path: JPEG/PNG already within max_width ship verbatim —
            // no decode, no resize, no re-encode.
            let ext_opt = match format {
                Some(image::ImageFormat::Jpeg) => Some("jpeg"),
                Some(image::ImageFormat::Png)  => Some("png"),
                _ => None,
            };
            if let Some(ext) = ext_opt
                && w <= max_width
            {
                profile::record_image_path(ImagePath::Fast);
                return Some(ProcessedImage {
                    url_sha1:     sha1.to_string(),
                    original_url: abs_url.to_string(),
                    filename:     format!("images/{}.{}", sha1, ext),
                    data:         bytes,
                });
            }
        }
    }

    // Slow path: full decode (the image is too wide, or it's webp/gif/ico/etc.)
    profile::record_image_path(ImagePath::Slow);

    let decoded = {
        let _span = tracing::info_span!("image_decode").entered();
        profile::cpu_timed(|| {
            let scaled = match image::guess_format(&bytes) {
                Ok(ImageFormat::Jpeg) => decode_jpeg_scaled(&bytes, max_width),
                _ => None,
            };
            scaled.map_or_else(|| image::load_from_memory(&bytes), Ok).map(|img| {
                let has_alpha = img.color().has_alpha();
                let img: DynamicImage = if has_alpha { img.into_rgba8().into() } else { img.into_rgb8().into() };
                (img, has_alpha)
            })
        })
    };
    let (img, has_alpha) = match decoded {
        Ok(d) => d,
        Err(e) => {
            log.println(&format!("Image decode error ({}): {}", abs_url, e));
            return None;
        }
    };

    // Resize if wider than max_width
    let img = if img.width() > max_width {
        let _span = tracing::info_span!("image_resize").entered();
        let new_h = ((img.height() as f64 * max_width as f64 / img.width() as f64) as u32).max(1);
        profile::cpu_timed(|| shrink(img, max_width, new_h))
    } else {
        img
    };

    // Encode
    let (ext, fmt) = if has_alpha { ("png", ImageFormat::Png) } else { ("jpeg", ImageFormat::Jpeg) };
    let encoded = {
        let _span = tracing::info_span!("image_encode").entered();
        profile::cpu_timed(|| {
            let mut buf = Vec::new();
            img.write_to(&mut Cursor::new(&mut buf), fmt).map(|()| buf)
        })
    };
    let data = match encoded {
        Ok(buf) => buf,
        Err(e) => {
            log.println(&format!("Image encode error ({}): {}", abs_url, e));
            return None;
        }
    };
    let filename = format!("images/{}.{}", sha1, ext);

    Some(ProcessedImage {
        url_sha1:     sha1.to_string(),
        original_url: abs_url.to_string(),
        filename,
        data,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn encoded(w: u32, h: u32, format: ImageFormat) -> Vec<u8> {
        let img = image::RgbImage::from_fn(w, h, |x, y| image::Rgb([(x % 256) as u8, (y % 256) as u8, 90]));
        let mut buf = Vec::new();
        img.write_to(&mut Cursor::new(&mut buf), format).unwrap();
        buf
    }

    fn process(bytes: Vec<u8>, max_width: u32) -> Option<ProcessedImage> {
        process_image_bytes(bytes, "https://example.com/i", "abc", max_width, &LogSink::new("", None))
    }

    #[test]
    fn wide_image_is_resized_to_max_width() {
        let out = process(encoded(1000, 500, ImageFormat::Jpeg), 460).unwrap();
        assert_eq!(out.filename, "images/abc.jpeg");
        let img = image::load_from_memory(&out.data).unwrap();
        assert_eq!((img.width(), img.height()), (460, 230));
    }

    #[test]
    fn scaled_jpeg_decode_stays_at_least_min_width() {
        // 2000 px wide: 1/4 scale gives 500 (>= 460); 1/8 would give 250.
        let img = decode_jpeg_scaled(&encoded(2000, 800, ImageFormat::Jpeg), 460).unwrap();
        assert_eq!((img.width(), img.height()), (500, 200));
        // 600 px wide: no reduced scale keeps 460, so it decodes at full size.
        let img = decode_jpeg_scaled(&encoded(600, 300, ImageFormat::Jpeg), 460).unwrap();
        assert_eq!(img.width(), 600);
        assert!(decode_jpeg_scaled(b"not a jpeg", 460).is_none());
    }

    #[test]
    fn area_weights_cover_every_source_sample_once() {
        for (src, dst) in [(1000, 460), (461, 460), (460, 460), (7, 1), (3000, 460)] {
            let weights = area_weights(src, dst);
            assert_eq!(weights.len(), dst as usize);
            let mut per_source = vec![0u64; src as usize];
            for (first, shares) in &weights {
                assert_eq!(shares.iter().sum::<u32>(), 1 << WEIGHT_BITS, "{src}->{dst}");
                for (k, share) in shares.iter().enumerate() {
                    per_source[first + k] += u64::from(*share);
                }
            }
            // Each source sample contributes dst/src of an output sample in total.
            let expected = (u64::from(dst) << WEIGHT_BITS) / u64::from(src);
            assert!(per_source.iter().all(|t| t.abs_diff(expected) <= u64::from(dst)), "{src}->{dst}");
        }
    }

    #[test]
    fn shrink_pixels_averages_areas() {
        // Flat colour stays exactly flat.
        let flat = vec![200u8; 10 * 6 * 3];
        assert!(shrink_pixels(&flat, 10, 6, 3, 4, 3).iter().all(|v| *v == 200));
        // 4x2 → 2x1, one channel: each output is the mean of a 2x2 block.
        let src = [0, 100, 10, 30, 0, 100, 10, 30];
        assert_eq!(shrink_pixels(&src, 4, 2, 1, 2, 1), [50, 20]);
    }

    #[test]
    fn narrow_jpeg_ships_unchanged() {
        let original = encoded(300, 200, ImageFormat::Jpeg);
        let out = process(original.clone(), 460).unwrap();
        assert_eq!(out.data, original);
    }

    #[test]
    fn narrow_webp_is_reencoded_without_resizing() {
        let out = process(encoded(300, 200, ImageFormat::WebP), 460).unwrap();
        assert_eq!(out.filename, "images/abc.jpeg");
        assert_eq!(image::load_from_memory(&out.data).unwrap().width(), 300);
    }

    #[test]
    fn image_over_pixel_limit_is_skipped() {
        // 5000 x 4000 = 20 MP; a flat PNG of that size is only a few KB.
        let img = image::GrayImage::new(5000, 4000);
        let mut buf = Vec::new();
        img.write_to(&mut Cursor::new(&mut buf), ImageFormat::Png).unwrap();
        assert!(process(buf, 460).is_none());
    }

    #[test]
    fn url_sha1_deterministic() {
        let h1 = url_sha1("https://example.com/image.jpg");
        let h2 = url_sha1("https://example.com/image.jpg");
        assert_eq!(h1, h2);
        assert_eq!(h1.len(), 40); // SHA1 hex is always 40 chars
    }

    #[test]
    fn image_ref_key_is_sha1_of_absolute_url() {
        let r = ImageRef { src: "a&amp;b".into(), url: "https://x.example/a&b".into() };
        assert_eq!(r.key(), url_sha1("https://x.example/a&b"));
    }

    #[test]
    fn url_sha1_different_urls_produce_different_hashes() {
        let h1 = url_sha1("https://example.com/a.jpg");
        let h2 = url_sha1("https://example.com/b.jpg");
        assert_ne!(h1, h2);
    }

    #[test]
    fn decode_html_entities_amp() {
        assert_eq!(decode_html_entities("a&amp;b"), "a&b");
    }

    #[test]
    fn decode_html_entities_lt_gt() {
        assert_eq!(decode_html_entities("&lt;div&gt;"), "<div>");
    }

    #[test]
    fn decode_html_entities_quotes() {
        assert_eq!(decode_html_entities("&quot;"), "\"");
        assert_eq!(decode_html_entities("&apos;"), "'");
        assert_eq!(decode_html_entities("&#39;"), "'");
    }

    #[test]
    fn decode_html_entities_mixed() {
        let input = "url?a=1&amp;b=2&amp;c=3";
        assert_eq!(decode_html_entities(input), "url?a=1&b=2&c=3");
    }

    #[test]
    fn decode_html_entities_fastpath_no_ampersand() {
        let s = "no entities here";
        assert_eq!(decode_html_entities(s), s);
    }

    #[test]
    fn image_refs_absolute() {
        let html = r#"<img src="https://cdn.example.com/photo.jpg" />"#;
        let pairs = image_refs(html, "https://example.com/article");
        assert_eq!(pairs.len(), 1);
        assert_eq!(pairs[0].src, "https://cdn.example.com/photo.jpg");
        assert_eq!(pairs[0].url, "https://cdn.example.com/photo.jpg");
    }

    #[test]
    fn image_refs_relative_resolved() {
        let html = r#"<img src="../images/photo.jpg" />"#;
        let pairs = image_refs(html, "https://example.com/posts/article");
        assert_eq!(pairs.len(), 1);
        assert_eq!(pairs[0].url, "https://example.com/images/photo.jpg");
    }

    #[test]
    fn image_refs_entity_encoded_src_decoded() {
        let html = r#"<img src="https://cdn.example.com/image?a=1&amp;b=2" />"#;
        let pairs = image_refs(html, "https://example.com/article");
        assert_eq!(pairs.len(), 1);
        // raw src preserved as-is, but abs URL has decoded ampersand
        assert_eq!(pairs[0].src, "https://cdn.example.com/image?a=1&amp;b=2");
        assert_eq!(pairs[0].url, "https://cdn.example.com/image?a=1&b=2");
    }

    #[test]
    fn image_refs_skips_data_uri() {
        let html = r#"<img src="data:image/png;base64,abc" />"#;
        let pairs = image_refs(html, "https://example.com/article");
        assert!(pairs.is_empty());
    }

    #[test]
    fn image_refs_skips_non_http_scheme() {
        let html = r#"<img src="ftp://example.com/img.jpg" />"#;
        let pairs = image_refs(html, "https://example.com/article");
        assert!(pairs.is_empty());
    }

    #[test]
    fn image_refs_invalid_article_url_returns_empty() {
        let html = r#"<img src="photo.jpg" />"#;
        let pairs = image_refs(html, "not-a-url");
        assert!(pairs.is_empty());
    }

    #[test]
    fn rewrite_img_srcs_replaces_matching_src() {
        let html = r#"<img src="https://cdn.example.com/photo.jpg" />"#;
        let mut map = HashMap::new();
        map.insert("https://cdn.example.com/photo.jpg".to_string(), "images/abc123.jpeg".to_string());
        let result = rewrite_img_srcs(html, &map);
        assert!(result.contains(r#"src="images/abc123.jpeg""#));
    }

    #[test]
    fn rewrite_img_srcs_no_match_unchanged() {
        let html = r#"<img src="https://cdn.example.com/other.jpg" />"#;
        let mut map = HashMap::new();
        map.insert("https://cdn.example.com/photo.jpg".to_string(), "images/abc123.jpeg".to_string());
        let result = rewrite_img_srcs(html, &map);
        assert!(result.contains(r#"src="https://cdn.example.com/other.jpg""#));
    }

    #[test]
    fn rewrite_img_srcs_empty_map_noop() {
        let html = r#"<img src="https://cdn.example.com/photo.jpg" />"#;
        let result = rewrite_img_srcs(html, &HashMap::new());
        assert_eq!(result, html);
    }

    #[test]
    fn strip_external_imgs_removes_http_src() {
        let html = r#"<p>text</p><img src="https://cdn.example.com/photo.jpg" />after"#;
        let result = strip_external_imgs(html);
        assert!(!result.contains("<img"));
        assert!(result.contains("<p>text</p>"));
    }

    #[test]
    fn strip_external_imgs_keeps_local_src() {
        let html = r#"<img src="images/abc123.jpeg" />"#;
        let result = strip_external_imgs(html);
        assert!(result.contains("<img"));
        assert!(result.contains("images/abc123.jpeg"));
    }
}
