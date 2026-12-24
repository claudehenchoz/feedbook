//! Favicon discovery, and preparation of the small icon printed on covers.

use image::RgbaImage;
use image::imageops::{self, FilterType};
use crate::model::CoverIcon;

/// Longest side of a prepared icon in cover pixels (72 layout units).
const ICON_SIDE: u32 = 144;

/// Discovers favicon candidates by scraping `<link rel="icon">` tags from the
/// site's homepage, falling back to `/favicon.ico`. Tries candidates largest-
/// first and returns the first one whose bytes decode as a raster image
/// at least 64 px wide/tall, or the first that decodes at all.
///
/// `feed_link` is the publication URL from the feed's channel/link element and
/// is tried first, since feed URLs are often hosted on a CDN or different domain.
pub async fn fetch_favicon(client: &wreq::Client, feed_url: &str, feed_link: Option<&str>) -> Option<Vec<u8>> {
    let parsed = url::Url::parse(feed_url).ok()?;
    let scheme = parsed.scheme();
    let original_host = parsed.host_str()?;

    // Attempt 0: use the feed's channel/link element (the publication site).
    // This is the most reliable source when the feed is hosted on a different domain,
    // e.g. feeds.feedburner.com serving content from arstechnica.com.
    if let Some(link) = feed_link
        && let Ok(parsed_link) = url::Url::parse(link)
        && let Some(link_host) = parsed_link.host_str()
    {
        // Skip if it's the same host we'll try anyway in attempt 1.
        if link_host != original_host
            && let Ok(base0) = url::Url::parse(&format!("{}://{}", parsed_link.scheme(), link_host))
            && let Some(bytes) = try_favicon_from_base(client, &base0).await
        {
            return Some(bytes);
        }
    }

    // Attempt 1: use the feed URL's host as-is.
    // For Feedburner-style feeds (feeds.example.com/foo) this often won't have
    // a usable homepage, but for direct feeds (example.com/feed.xml) it will.
    let base1 = url::Url::parse(&format!("{}://{}", scheme, original_host)).ok()?;
    if let Some(bytes) = try_favicon_from_base(client, &base1).await {
        return Some(bytes);
    }

    // Attempt 2: reduce to apex domain and try again.
    // "feeds.arstechnica.com" → "arstechnica.com"
    // "www.bbc.co.uk"         → "bbc.co.uk"
    let apex_host = crate::hostname::apex(original_host);
    if apex_host != original_host
        && let Ok(base2) = url::Url::parse(&format!("{}://{}", scheme, apex_host))
        && let Some(bytes) = try_favicon_from_base(client, &base2).await
    {
        return Some(bytes);
    }

    None
}

/// Tries to find a usable favicon for the site rooted at `base`.
/// Scrapes <link rel="icon"> tags from the homepage, falls back to /favicon.ico,
/// and returns the largest decodable raster image (preferring ≥64 px).
async fn try_favicon_from_base(client: &wreq::Client, base: &url::Url) -> Option<Vec<u8>> {
    use dom_query::Document;

    let mut candidates: Vec<(u32, url::Url)> = Vec::new();

    // Fetch homepage HTML (best-effort)
    if let Ok(resp) = client.get(base.as_str()).send().await
        && resp.status().is_success()
        && let Ok(body) = resp.text().await
    {
        let doc = Document::from(body.as_str());

        let selectors: &[(&str, u32)] = &[
            ("link[rel='apple-touch-icon']", 180),
            ("link[rel='apple-touch-icon-precomposed']", 180),
            ("link[rel='icon']", 32),
            ("link[rel='shortcut icon']", 16),
        ];

        for (sel, default_size) in selectors {
            for node in doc.select(sel).iter() {
                let href = node.attr("href").unwrap_or_default();
                if href.is_empty() {
                    continue;
                }
                let abs = match base.join(&href) {
                    Ok(u) if u.scheme() == "http" || u.scheme() == "https" => u,
                    _ => continue,
                };
                let size = node
                    .attr("sizes")
                    .and_then(|s| s.split(['x', 'X']).next().map(|n| n.to_string()))
                    .and_then(|n| n.trim().parse::<u32>().ok())
                    .unwrap_or(*default_size);
                candidates.push((size, abs));
            }
        }
    }

    // Always try /favicon.ico as a last resort
    if let Ok(u) = base.join("/favicon.ico") {
        candidates.push((16, u));
    }

    if candidates.is_empty() {
        return None;
    }

    // Sort largest-first, dedupe by URL while preserving order
    candidates.sort_by_key(|(size, _)| std::cmp::Reverse(*size));
    let mut seen = std::collections::HashSet::new();
    candidates.retain(|(_, u)| seen.insert(u.clone()));

    let mut fallback: Option<Vec<u8>> = None;

    for (_, url) in candidates {
        let bytes = match client.get(url.as_str()).send().await {
            Ok(resp) if resp.status().is_success() => match resp.bytes().await {
                Ok(b) if !b.is_empty() => b.to_vec(),
                _ => continue,
            },
            _ => continue,
        };

        // Quick magic-number check before handing to the decoder — avoids
        // trying to decode HTML error pages served with image content-types.
        if !looks_like_image(&bytes) {
            continue;
        }

        let img = match image::load_from_memory(&bytes) {
            Ok(img) => img,
            Err(_) => continue,
        };

        if img.width().max(img.height()) >= 64 {
            return Some(bytes);
        }

        if fallback.is_none() {
            fallback = Some(bytes);
        }
    }

    fallback
}

/// Quick check of file magic to verify bytes look like a supported image format.
/// Avoids handing HTML or other garbage to the image decoder.
fn looks_like_image(bytes: &[u8]) -> bool {
    if bytes.len() < 8 {
        return false;
    }
    // PNG
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1A, b'\n']) { return true; }
    // JPEG
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) { return true; }
    // GIF
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") { return true; }
    // ICO (00 00 01 00) or CUR (00 00 02 00)
    if bytes.starts_with(&[0x00, 0x00, 0x01, 0x00]) { return true; }
    // WebP: "RIFF" + 4 size bytes + "WEBP"
    if bytes.starts_with(b"RIFF") && bytes.len() >= 12 && &bytes[8..12] == b"WEBP" { return true; }
    // BMP
    if bytes.starts_with(b"BM") { return true; }
    false
}

/// Decodes a favicon and brings it to its final printed size, so that drawing
/// it on a cover is a plain copy. Returns `None` if the bytes don't decode.
pub fn prepare_icon(bytes: &[u8]) -> Option<CoverIcon> {
    let src = image::load_from_memory(bytes).ok()?.into_rgba8();
    let longest = src.width().max(src.height());
    // Tiny icons are enlarged a little, never to full size: a blurry 144 px
    // version of a 16 px icon looks worse than a small one.
    let target = match longest {
        0 => return None,
        1..=24 => 64,
        25..=95 => 96,
        n => n.min(ICON_SIDE),
    };
    let scaled = |n: u32| ((n * target + longest / 2) / longest).max(1);
    let (w, h) = (scaled(src.width()), scaled(src.height()));
    let filter = if target < longest { FilterType::Triangle } else { FilterType::CatmullRom };
    let resized = if (w, h) == src.dimensions() { src } else { imageops::resize(&premultiplied(src), w, h, filter) };
    let resized = if target == longest { resized } else { unpremultiplied(resized) };

    let mut square = RgbaImage::new(target, target);
    imageops::replace(&mut square, &resized, ((target - w) / 2).into(), ((target - h) / 2).into());
    round_opaque_corners(&mut square);
    CoverIcon::from_raw(target, target, square.into_raw())
}

/// Resizing straight alpha bleeds the (arbitrary) colour of transparent pixels
/// into the edges, so colours are weighted by alpha first.
fn premultiplied(mut img: RgbaImage) -> RgbaImage {
    for p in img.pixels_mut() {
        let a = u32::from(p[3]);
        for c in 0..3 {
            p[c] = ((u32::from(p[c]) * a + 127) / 255) as u8;
        }
    }
    img
}

fn unpremultiplied(mut img: RgbaImage) -> RgbaImage {
    for p in img.pixels_mut() {
        let a = u32::from(p[3]);
        for c in 0..3 {
            p[c] = (u32::from(p[c]) * 255 + a / 2).checked_div(a).unwrap_or(0).min(255) as u8;
        }
    }
    img
}

/// Touch icons are full squares that the platform is expected to mask.
fn round_opaque_corners(img: &mut RgbaImage) {
    let side = img.width();
    let last = side - 1;
    if [(0, 0), (last, 0), (0, last), (last, last)].iter().any(|&(x, y)| img.get_pixel(x, y)[3] < 250) {
        return;
    }
    let radius = side as f32 * 0.2;
    for y in 0..side {
        for x in 0..side {
            let dx = radius - (x.min(last - x) as f32 + 0.5);
            let dy = radius - (y.min(last - y) as f32 + 0.5);
            if dx > 0.0 && dy > 0.0 {
                let coverage = (radius - dx.hypot(dy) + 0.5).clamp(0.0, 1.0);
                img.get_pixel_mut(x, y)[3] = (coverage * 255.0) as u8;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ── looks_like_image ──────────────────────────────────────────────────────

    #[test]
    fn looks_like_image_png() {
        let png_magic = [0x89u8, b'P', b'N', b'G', b'\r', b'\n', 0x1A, b'\n', 0, 0, 0, 0];
        assert!(looks_like_image(&png_magic));
    }

    #[test]
    fn looks_like_image_jpeg() {
        let jpeg_magic = [0xFFu8, 0xD8, 0xFF, 0xE0, 0, 0, 0, 0];
        assert!(looks_like_image(&jpeg_magic));
    }

    #[test]
    fn looks_like_image_html_returns_false() {
        let html = b"<!DOCTYPE html><html>";
        assert!(!looks_like_image(html));
    }

    #[test]
    fn looks_like_image_too_short_returns_false() {
        assert!(!looks_like_image(&[0xFF, 0xD8]));
    }

    // ── prepare_icon ──────────────────────────────────────────────────────────

    fn png(w: u32, h: u32, pixel: [u8; 4]) -> Vec<u8> {
        let mut out = std::io::Cursor::new(Vec::new());
        RgbaImage::from_pixel(w, h, image::Rgba(pixel)).write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    }

    #[test]
    fn icon_sizes_never_exceed_the_printed_side() {
        for (src, expected) in [(16, 64), (32, 96), (96, 96), (128, 128), (180, 144)] {
            assert_eq!(prepare_icon(&png(src, src, [9, 9, 9, 255])).unwrap().side, expected, "{src}px source");
        }
    }

    #[test]
    fn non_square_icon_is_centred_not_stretched() {
        let icon = prepare_icon(&png(288, 144, [200, 0, 0, 255])).unwrap();
        let alpha = |x: u32, y: u32| icon.rgba[((y * icon.side + x) * 4 + 3) as usize];
        assert_eq!((alpha(72, 5), alpha(72, 72), alpha(72, 138)), (0, 255, 0));
    }

    #[test]
    fn opaque_square_icon_gets_round_corners() {
        let icon = prepare_icon(&png(144, 144, [200, 0, 0, 255])).unwrap();
        assert_eq!(icon.rgba[3], 0);
        assert_eq!(&icon.rgba[(72 * 144 + 72) * 4..][..4], [200, 0, 0, 255]);
    }

    #[test]
    fn semi_transparent_colour_survives_resizing() {
        let icon = prepare_icon(&png(288, 288, [200, 100, 50, 128])).unwrap();
        let p = &icon.rgba[(72 * 144 + 72) * 4..][..4];
        assert!(p[0].abs_diff(200) <= 2 && p[1].abs_diff(100) <= 2 && p[2].abs_diff(50) <= 2, "{p:?}");
    }

    #[test]
    fn garbage_is_not_an_icon() {
        assert!(prepare_icon(b"<!DOCTYPE html>").is_none());
    }
}
