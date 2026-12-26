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

    let status = response.status();
    let bytes = response.bytes().await?;
    let feed_parse_span = tracing::info_span!("feed_parse");
    let feed = tokio::task::spawn_blocking(move || {
        let _enter = feed_parse_span.enter();
        crate::profile::cpu_timed(|| parse_feed(bytes.as_ref()))
    })
    .await
    .map_err(|e| AppError::Other(format!("Parse task panicked: {e}")))?
    // An error page is no feed, but its status says more than the parser does.
    .map_err(|e| if status.is_success() { AppError::Feed(e.to_string()) } else { AppError::Status(status.as_u16()) })?;

    let feed_title = feed
        .title
        .map(plain_text)
        .unwrap_or_else(|| DEFAULT_TITLE.to_string());

    let feed_link = feed.links.into_iter().next().map(|l| l.href);

    let items: Vec<FeedItem> = feed
        .entries
        .into_iter()
        .filter_map(|entry| {
            let url = entry.links.into_iter().next()?.href;
            Some(FeedItem {
                url,
                title: entry.title.map(plain_text),
                author: entry.authors.into_iter().next().and_then(|a| a.name),
                date: entry.published.or(entry.updated)
                    .and_then(|dt| utc_from_nanos(dt.timestamp().as_nanosecond())),
                content: entry.content.and_then(|c| c.body).filter(|b| !b.trim().is_empty()),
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

fn parse_feed(bytes: &[u8]) -> Result<feed_rs::model::Feed, feed_rs::parser::ParseFeedError> {
    let cleaned = strip_empty_text_elements(bytes);
    feed_rs::parser::parse(cleaned.as_slice())
}

fn strip_empty_text_elements(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        if input[i..].starts_with(b"<![CDATA[") {
            let end = input[i + 9..]
                .windows(3)
                .position(|w| w == b"]]>")
                .map_or(input.len(), |p| i + 9 + p + 3);
            out.extend_from_slice(&input[i..end]);
            i = end;
            continue;
        }
        if input[i..].starts_with(b"<!--") {
            let end = input[i + 4..]
                .windows(3)
                .position(|w| w == b"-->")
                .map_or(input.len(), |p| i + 4 + p + 3);
            out.extend_from_slice(&input[i..end]);
            i = end;
            continue;
        }
        if input[i] == b'<'
            && !matches!(input.get(i + 1), Some(b'/' | b'!' | b'?' | b'<'))
            && let Some((name_end, tag_end, self_closing)) = scan_start_tag(input, i)
        {
            let name = local_name(&input[i + 1..name_end]);
            if is_text_element(name) {
                if self_closing {
                    i = tag_end;
                    continue;
                }
                if let Some(close_end) = scan_empty_element_end(input, tag_end, name) {
                    i = close_end;
                    continue;
                }
            }
            out.extend_from_slice(&input[i..tag_end]);
            i = tag_end;
            continue;
        }
        out.push(input[i]);
        i += 1;
    }
    out
}

fn scan_start_tag(input: &[u8], start: usize) -> Option<(usize, usize, bool)> {
    let mut i = start + 1;
    let name_start = i;
    while i < input.len()
        && !input[i].is_ascii_whitespace()
        && !matches!(input[i], b'/' | b'>')
    {
        i += 1;
    }
    let name_end = i;
    if name_end == name_start {
        return None;
    }
    let mut quote = None;
    while i < input.len() {
        let b = input[i];
        match quote {
            Some(q) if b == q => quote = None,
            Some(_) => {}
            None if b == b'"' || b == b'\'' => quote = Some(b),
            None if b == b'>' => {
                let mut last = i;
                while last > name_end && input[last - 1].is_ascii_whitespace() {
                    last -= 1;
                }
                let self_closing = last > name_end && input[last - 1] == b'/';
                return Some((name_end, i + 1, self_closing));
            }
            None => {}
        }
        i += 1;
    }
    None
}

fn scan_empty_element_end(input: &[u8], content_start: usize, name: &[u8]) -> Option<usize> {
    let mut i = content_start;
    loop {
        while i < input.len() && input[i].is_ascii_whitespace() {
            i += 1;
        }
        if !input[i..].starts_with(b"<![CDATA[") {
            break;
        }
        let inner_start = i + 9;
        let rel_end = input[inner_start..].windows(3).position(|w| w == b"]]>")?;
        if !input[inner_start..inner_start + rel_end]
            .iter()
            .all(|b| b.is_ascii_whitespace())
        {
            return None;
        }
        i = inner_start + rel_end + 3;
    }
    if !input[i..].starts_with(b"</") {
        return None;
    }
    let mut j = i + 2;
    let close_start = j;
    while j < input.len() && !input[j].is_ascii_whitespace() && input[j] != b'>' {
        j += 1;
    }
    if local_name(&input[close_start..j]) != name {
        return None;
    }
    while j < input.len() && input[j].is_ascii_whitespace() {
        j += 1;
    }
    if input.get(j) != Some(&b'>') {
        return None;
    }
    Some(j + 1)
}

fn local_name(name: &[u8]) -> &[u8] {
    name.rsplit(|&b| b == b':').next().unwrap_or(name)
}

fn is_text_element(name: &[u8]) -> bool {
    name == b"title".as_slice()
        || name == b"subtitle".as_slice()
        || name == b"rights".as_slice()
        || name == b"summary".as_slice()
        || name == b"content".as_slice()
}

/// A feed text construct as plain text. Atom `type="html"` titles (e.g. The
/// Atlantic's `A Little <em>The Crucible</em>`) are reduced to their text so
/// markup doesn't show up escaped in chapter headings and the TOC.
fn plain_text(text: feed_rs::model::Text) -> String {
    match text.content_type.as_str() {
        "text/html" | "application/xhtml+xml" =>
            dom_query::Document::fragment(text.content.as_str()).text().trim().to_string(),
        _ => text.content,
    }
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
    async fn fetch_feed_captures_embedded_content() {
        let atom = r#"<?xml version="1.0" encoding="utf-8"?>
<feed xmlns="http://www.w3.org/2005/Atom"><title>A</title>
<entry><title>Full &amp; &lt;i&gt;plain&lt;/i&gt;</title><link href="https://example.com/full"/>
<content type="html">&lt;p&gt;Whole &lt;b&gt;article&lt;/b&gt;&lt;/p&gt;</content>
<summary type="html">teaser</summary></entry>
<entry><title type="html">A Little &lt;em&gt;The Crucible&lt;/em&gt; &amp;amp; more</title><link href="https://example.com/bare"/></entry>
</feed>"#;
        let rss = r#"<?xml version="1.0"?>
<rss version="2.0" xmlns:content="http://purl.org/rss/1.0/modules/content/"><channel><title>R</title>
<item><link>https://example.com/r</link><description>teaser</description>
<content:encoded><![CDATA[<p>RSS body</p>]]></content:encoded></item>
</channel></rss>"#;
        let server = MockServer::start();
        server.mock(|when, then| { when.method(GET).path("/atom.xml"); then.status(200).body(atom); });
        server.mock(|when, then| { when.method(GET).path("/rss.xml"); then.status(200).body(rss); });
        let client = test_client();

        let data = fetch_feed(&client, &server.url("/atom.xml"), None, None).await.unwrap().feed.unwrap();
        assert_eq!(data.items[0].content.as_deref(), Some("<p>Whole <b>article</b></p>"));
        assert_eq!(data.items[0].title.as_deref(), Some("Full & <i>plain</i>"), "plain title untouched");
        assert_eq!(data.items[1].title.as_deref(), Some("A Little The Crucible & more"), "html title flattened");
        assert!(data.items[1].content.is_none());

        let data = fetch_feed(&client, &server.url("/rss.xml"), None, None).await.unwrap().feed.unwrap();
        assert_eq!(data.items[0].content.as_deref(), Some("<p>RSS body</p>"));
    }

    #[tokio::test]
    async fn fetch_feed_tolerates_empty_atom_text_elements() {
        let atom = r#"<?xml version="1.0" encoding="utf-8"?>
<feed xmlns="http://www.w3.org/2005/Atom"><title>Jekyll</title>
<entry><title>One</title><link href="https://example.com/1"/>
<summary type="html"><![CDATA[]]></summary>
<content type="html">&lt;p&gt;Body&lt;/p&gt;</content></entry>
<entry><title>Two</title><link href="https://example.com/2"/>
<summary type="html"/></entry>
<entry><title>Three</title><link href="https://example.com/3"/>
<content type="html"><![CDATA[]]></content></entry>
</feed>"#;
        let server = MockServer::start();
        server.mock(|when, then| { when.method(GET).path("/jekyll.xml"); then.status(200).body(atom); });
        let client = test_client();
        let data = fetch_feed(&client, &server.url("/jekyll.xml"), None, None).await.unwrap().feed.unwrap();
        assert_eq!(data.title, "Jekyll");
        assert_eq!(data.items.len(), 3);
        assert_eq!(data.items[0].content.as_deref(), Some("<p>Body</p>"));
        assert!(data.items[1].content.is_none());
        assert!(data.items[2].content.is_none());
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
