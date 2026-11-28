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
