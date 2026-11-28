use chrono::{DateTime, Utc};
use crate::error::AppError;
use crate::model::FeedItem;

/// Title used when neither the feed nor the cache provides one.
pub const DEFAULT_TITLE: &str = "Feed";

pub struct FeedData {
    pub title: String,
    pub date:  Option<DateTime<Utc>>,
    pub link:  Option<String>,
    pub items: Vec<FeedItem>,
}

pub struct FetchOutcome {
    pub feed:          Option<FeedData>,
    pub etag:          Option<String>,
    pub last_modified: Option<String>,
}

pub async fn fetch_feed(
    client: &wreq::Client,
    url: &str,
    cached_etag: Option<&str>,
    cached_last_modified: Option<&str>,
) -> Result<FetchOutcome, AppError> {
    let mut req = client.get(url);
    if let Some(etag) = cached_etag {
        req = req.header(wreq::header::IF_NONE_MATCH, etag);
    }
    if let Some(lm) = cached_last_modified {
        req = req.header(wreq::header::IF_MODIFIED_SINCE, lm);
    }
    let response = req.send().await?;

    let etag = response.headers()
        .get(wreq::header::ETAG)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let last_modified = response.headers()
        .get(wreq::header::LAST_MODIFIED)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);

    if response.status() == wreq::StatusCode::NOT_MODIFIED {
        return Ok(FetchOutcome { feed: None, etag, last_modified });
    }

    let bytes = response.bytes().await?;
    let feed_parse_span = tracing::info_span!("feed_parse");
    let feed = tokio::task::spawn_blocking(move || {
        let _enter = feed_parse_span.enter();
        crate::profile::cpu_timed(|| feed_rs::parser::parse(bytes.as_ref()))
    })
    .await
    .map_err(|e| AppError::Other(format!("Parse task panicked: {e}")))?
    .map_err(|e| AppError::Feed(e.to_string()))?;

    let feed_title = feed
        .title
        .map(|t| t.content)
        .unwrap_or_else(|| DEFAULT_TITLE.to_string());

    let feed_link = feed.links.into_iter().next().map(|l| l.href);

    let items: Vec<FeedItem> = feed
        .entries
        .into_iter()
        .filter_map(|entry| {
            let url = entry.links.into_iter().next()?.href;
            Some(FeedItem {
                url,
                title: entry.title.map(|t| t.content),
                author: entry.authors.into_iter().next().and_then(|a| a.name),
                date: entry.published.or(entry.updated)
                    .and_then(|dt| utc_from_nanos(dt.timestamp().as_nanosecond())),
            })
        })
        .collect();

    // Prefer feed-level date; fall back to the most recent article date.
    let feed_date = feed.published.or(feed.updated)
        .and_then(|dt| utc_from_nanos(dt.timestamp().as_nanosecond()))
        .or_else(|| items.iter().filter_map(|i| i.date).max());

    Ok(FetchOutcome {
        feed: Some(FeedData { title: feed_title, date: feed_date, link: feed_link, items }),
        etag,
        last_modified,
    })
}

/// feed-rs reports instants as jiff values; the rest of feedbook uses chrono.
/// Converts via total nanoseconds since the epoch (Euclidean split, so pre-1970
/// instants keep a non-negative sub-second part).
fn utc_from_nanos(nanos: i128) -> Option<DateTime<Utc>> {
    let secs = i64::try_from(nanos.div_euclid(1_000_000_000)).ok()?;
    let sub = u32::try_from(nanos.rem_euclid(1_000_000_000)).ok()?;
    DateTime::from_timestamp(secs, sub)
}

#[cfg(test)]
mod tests {
    use super::*;
    use httpmock::prelude::*;

    #[test]
    fn utc_from_nanos_round_trips() {
        let dt = DateTime::parse_from_rfc3339("2024-01-15T12:00:00.250Z").unwrap().with_timezone(&Utc);
        let nanos = i128::from(dt.timestamp()) * 1_000_000_000 + i128::from(dt.timestamp_subsec_nanos());
        assert_eq!(utc_from_nanos(nanos), Some(dt));
    }

    #[test]
    fn utc_from_nanos_handles_pre_epoch() {
        // 1969-12-31T23:59:59.5Z
        let dt = utc_from_nanos(-500_000_000).unwrap();
        assert_eq!(dt.to_rfc3339(), "1969-12-31T23:59:59.500+00:00");
    }

    /// Regression for the feed-rs 3 (jiff) migration: timezone offsets in feeds
    /// must still normalize to the same UTC instant.
    #[tokio::test]
    async fn feed_dates_normalize_to_utc() {
        let rss = r#"<?xml version="1.0"?><rss version="2.0"><channel><title>T</title>
<item><link>https://example.com/a</link><pubDate>Mon, 15 Jan 2024 14:00:00 +0200</pubDate></item>
</channel></rss>"#;
        let server = MockServer::start();
        server.mock(|when, then| {
            when.method(GET).path("/tz.xml");
            then.status(200).body(rss);
        });
        let data = fetch_feed(&wreq::Client::new(), &server.url("/tz.xml"), None, None).await.unwrap().feed.unwrap();
        assert_eq!(data.items[0].date.unwrap().to_rfc3339(), "2024-01-15T12:00:00+00:00");
        assert_eq!(data.date, data.items[0].date, "feed date falls back to newest item");
    }

    const RSS_FEED: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:dc="http://purl.org/dc/elements/1.1/">
  <channel>
    <title>Test RSS Feed</title>
    <link>https://example.com</link>
    <description>A test feed</description>
    <item>
      <title>Article One</title>
      <link>https://example.com/article-1</link>
      <dc:creator>John Doe</dc:creator>
      <pubDate>Mon, 15 Jan 2024 12:00:00 +0000</pubDate>
    </item>
    <item>
      <title>Article Two</title>
      <link>https://example.com/article-2</link>
    </item>
  </channel>
</rss>"#;

    const ATOM_FEED: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns="http://www.w3.org/2005/Atom">
  <title>Test Atom Feed</title>
  <entry>
    <title>Atom Article</title>
    <link href="https://example.com/atom-article"/>
    <author><name>Jane Doe</name></author>
    <published>2024-01-15T12:00:00Z</published>
  </entry>
</feed>"#;

    fn test_client() -> wreq::Client {
        wreq::Client::new()
    }

    #[tokio::test]
    async fn fetch_rss_feed_parses_title_and_items() {
        let server = MockServer::start();
        server.mock(|when, then| {
            when.method(GET).path("/feed.xml");
            then.status(200)
                .header("content-type", "application/rss+xml")
                .body(RSS_FEED);
        });
        let client = test_client();
        let outcome = fetch_feed(&client, &server.url("/feed.xml"), None, None).await;
        assert!(outcome.is_ok(), "fetch_feed failed");
        let data = outcome.unwrap().feed.unwrap();
        assert_eq!(data.title, "Test RSS Feed");
        assert_eq!(data.items.len(), 2);
        assert_eq!(data.items[0].url, "https://example.com/article-1");
        assert_eq!(data.items[0].title.as_deref(), Some("Article One"));
        assert_eq!(data.items[0].author.as_deref(), Some("John Doe"));
        assert!(data.items[0].date.is_some());
        assert_eq!(data.items[1].url, "https://example.com/article-2");
    }

    #[tokio::test]
    async fn fetch_atom_feed_parses_correctly() {
        let server = MockServer::start();
        server.mock(|when, then| {
            when.method(GET).path("/atom.xml");
            then.status(200)
                .header("content-type", "application/atom+xml")
                .body(ATOM_FEED);
        });
        let client = test_client();
        let data = fetch_feed(&client, &server.url("/atom.xml"), None, None).await.unwrap().feed.unwrap();
        assert_eq!(data.title, "Test Atom Feed");
        assert_eq!(data.items.len(), 1);
        assert_eq!(data.items[0].url, "https://example.com/atom-article");
        assert_eq!(data.items[0].author.as_deref(), Some("Jane Doe"));
    }

    #[tokio::test]
    async fn fetch_feed_empty_channel_returns_no_items() {
        let empty_feed = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0"><channel><title>Empty</title></channel></rss>"#;
        let server = MockServer::start();
        server.mock(|when, then| {
            when.method(GET).path("/empty.xml");
            then.status(200).body(empty_feed);
        });
        let client = test_client();
        let data = fetch_feed(&client, &server.url("/empty.xml"), None, None).await.unwrap().feed.unwrap();
        assert!(data.items.is_empty());
    }

    #[tokio::test]
    async fn fetch_feed_missing_title_uses_default() {
        let no_title_feed = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0"><channel><item><link>https://example.com/a</link></item></channel></rss>"#;
        let server = MockServer::start();
        server.mock(|when, then| {
            when.method(GET).path("/notitle.xml");
            then.status(200).body(no_title_feed);
        });
        let client = test_client();
        let data = fetch_feed(&client, &server.url("/notitle.xml"), None, None).await.unwrap().feed.unwrap();
        assert_eq!(data.title, "Feed");
    }

    #[tokio::test]
    async fn fetch_feed_http_error_returns_err() {
        let server = MockServer::start();
        server.mock(|when, then| {
            when.method(GET).path("/error.xml");
            then.status(500);
        });
        let client = test_client();
        let result = fetch_feed(&client, &server.url("/error.xml"), None, None).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn fetch_feed_304_returns_not_modified() {
        let server = MockServer::start();
        server.mock(|when, then| {
            when.method(GET).path("/feed.xml")
                .header("If-None-Match", "\"abc123\"");
            then.status(304)
                .header("ETag", "\"abc123\"");
        });
        let client = test_client();
        let outcome = fetch_feed(&client, &server.url("/feed.xml"), Some("\"abc123\""), None)
            .await
            .unwrap();
        assert!(outcome.feed.is_none());
        assert_eq!(outcome.etag.as_deref(), Some("\"abc123\""));
    }

    #[tokio::test]
    async fn fetch_feed_etag_captured_from_200() {
        let server = MockServer::start();
        server.mock(|when, then| {
            when.method(GET).path("/feed.xml");
            then.status(200)
                .header("ETag", "\"v1\"")
                .header("Last-Modified", "Mon, 01 Jan 2024 00:00:00 GMT")
                .header("content-type", "application/rss+xml")
                .body(RSS_FEED);
        });
        let client = test_client();
        let outcome = fetch_feed(&client, &server.url("/feed.xml"), None, None).await.unwrap();
        assert!(outcome.feed.is_some());
        assert_eq!(outcome.etag.as_deref(), Some("\"v1\""));
        assert_eq!(outcome.last_modified.as_deref(), Some("Mon, 01 Jan 2024 00:00:00 GMT"));
    }
}
