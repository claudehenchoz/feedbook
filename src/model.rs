//! Plain data shared across pipeline stages. Producers (scraper, images),
//! storage (cache) and output (epub) all speak these types; none of them
//! depends on another stage just to name its data.

use chrono::{DateTime, Utc};

/// One article as stored in the cache and rendered as an EPUB chapter.
/// `html` is sanitized XHTML with original (remote) image URLs; `None` when
/// extraction failed (the URL is still cached so it isn't re-fetched every run).
#[derive(Clone)]
pub struct Article {
    pub url:    String,
    pub title:  Option<String>,
    pub author: Option<String>,
    pub date:   Option<DateTime<Utc>>,
    pub html:   Option<String>,
}

/// An image ready for embedding, keyed by the SHA-1 of `original_url` (`images::url_sha1`).
pub struct ProcessedImage {
    pub url_sha1:     String,
    pub original_url: String,
    pub filename:     String, // e.g. "images/deadbeef....jpeg"
    pub data:         Vec<u8>,
}

/// One entry from a feed: where the article lives plus the feed's own metadata
/// (used when the article page provides none).
pub struct FeedItem {
    pub url: String,
    pub title: Option<String>,
    pub author: Option<String>,
    pub date: Option<DateTime<Utc>>,
    /// Full article HTML embedded in the feed (Atom `<content>`, RSS
    /// `content:encoded`), unsanitized. Used instead of scraping when the
    /// feed's `feed_content` option is on.
    pub content: Option<String>,
}

/// A publication's favicon at its printed size: square, straight-alpha RGBA.
/// Cached per feed; `side == 0` records that the site has no usable icon.
#[derive(Clone, Debug)]
pub struct CoverIcon {
    pub side: u32,
    pub rgba: Vec<u8>,
}

impl CoverIcon {
    pub fn missing() -> Self {
        Self { side: 0, rgba: Vec::new() }
    }

    /// Rebuilds an icon from cached bytes, rejecting inconsistent rows.
    pub fn from_raw(width: u32, height: u32, rgba: Vec<u8>) -> Option<Self> {
        (width == height && width <= 256 && rgba.len() == (width * height * 4) as usize)
            .then_some(Self { side: width, rgba })
    }
}
