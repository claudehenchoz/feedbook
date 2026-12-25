use std::sync::Arc;
use tracing::Instrument as _;
use ammonia::Builder;
use tokio::sync::Semaphore;
use chrono::{DateTime, Utc};
use dom_query::Document;
use dom_smoothie::Readability;
use crate::model::FeedItem;
use crate::log::LogSink;
use crate::model::Article;
use crate::sanitize::sanitize_html;
use crate::http::Http;

fn parse_date(s: &str) -> Option<DateTime<Utc>> {
    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        return Some(dt.with_timezone(&Utc));
    }
    if let Ok(dt) = DateTime::parse_from_rfc2822(s) {
        return Some(dt.with_timezone(&Utc));
    }
    None
}

/// Strips every element matching one of `selectors`.
fn remove_matching(doc: &Document, selectors: Option<&[String]>) {
    for sel in selectors.unwrap_or_default() {
        doc.select(sel).remove();
    }
}

/// Resolves relative `<img src>` values (`//host/a.jpg`, `/a.jpg`, `a.jpg`)
/// against the article URL. The sanitizer drops relative URLs, so this has to
/// happen before it runs or the images are lost. Links are left alone.
fn absolutize_image_srcs(doc: &Document, article_url: &str) {
    let Ok(base) = url::Url::parse(article_url) else { return };
    for img in doc.select("img[src]").iter() {
        let Some(src) = img.attr("src") else { continue };
        let src = src.trim();
        if !src.is_empty()
            && url::Url::parse(src) == Err(url::ParseError::RelativeUrlWithoutBase)
            && let Ok(resolved) = base.join(src)
        {
            img.set_attr("src", resolved.as_str());
        }
    }
}

/// Builds an article from the HTML the feed itself carries (no page fetch,
/// no Readability): `data-*` hygiene, `remove_selectors`, absolute image URLs,
/// then sanitizing.
/// Runs on the blocking pool under a `cpu_sem` permit like scraping does.
/// Title, author and date come from the feed item.
pub async fn article_from_feed(
    item: FeedItem,
    html: String,
    sanitizer: Arc<Builder<'static>>,
    cpu_sem: &Semaphore,
    remove_selectors: Option<Arc<Vec<String>>>,
) -> Article {
    let _permit = cpu_sem.acquire().await.expect("cpu semaphore is never closed");
    let span = tracing::info_span!("sanitize_html");
    let article_url = item.url.clone();
    let sanitized = tokio::task::spawn_blocking(move || {
        let _enter = span.enter();
        crate::profile::cpu_timed(|| {
            let cleaned = crate::sanitize::sanitize_data_attrs(&html);
            let doc = Document::fragment(cleaned.as_str());
            remove_matching(&doc, remove_selectors.as_deref().map(Vec::as_slice));
            absolutize_image_srcs(&doc, &article_url);
            sanitize_html(&sanitizer, &doc.html_root().inner_html())
        })
    })
    .await
    .ok(); // JoinError → cached with no content, like a Readability failure

    Article { url: item.url, title: item.title, author: item.author, date: item.date, html: sanitized }
}

/// Fetches and extracts one article. Extraction and sanitizing run on the
/// blocking pool under a `cpu_sem` permit, so they neither stall the task that
/// drives the network nor pile up more parsed pages than there are cores.
pub async fn scrape_article(
    http: &Http,
    item: FeedItem,
    sanitizer: Arc<Builder<'static>>,
    cpu_sem: &Semaphore,
    log: LogSink,
    content_selectors: Option<Arc<Vec<String>>>,
    remove_selectors: Option<Arc<Vec<String>>>,
) -> Option<Article> {
    let html_opt = {
        match http.get_throttled(&item.url).instrument(tracing::info_span!("http_fetch")).await {
            Err(e) => { log.println(&format!("HTTP fetch error ({}): {}", item.url, e)); None }
            Ok(resp) => match resp.text().await {
                Err(e) => { log.println(&format!("HTTP read error ({}): {}", item.url, e)); None }
                Ok(h) => Some(h),
            },
        }
    };
    let html = match html_opt {
        Some(h) => h,
        None => return None,
    };

    let _permit = cpu_sem.acquire().await.expect("cpu semaphore is never closed");

    let html = if let Some(content_sels) = content_selectors {
        let remove_sels = remove_selectors;
        let sanitizer = sanitizer.clone();
        let article_url = item.url.clone();
        let outcome = tokio::task::spawn_blocking(move || {
            let cleaned = crate::sanitize::sanitize_data_attrs(&html);
            let doc = Document::from(cleaned.as_str());
            remove_matching(&doc, remove_sels.as_deref().map(Vec::as_slice));
            absolutize_image_srcs(&doc, &article_url);
            let mut extracted = String::new();
            for sel in content_sels.iter() {
                for node in doc.select(sel).iter() {
                    extracted.push_str(node.html().as_ref());
                    extracted.push('\n');
                }
            }
            if extracted.is_empty() {
                // Nothing matched: hand the page back for Readability.
                return Err(html);
            }
            let _span = tracing::info_span!("sanitize_html").entered();
            Ok(sanitize_html(&sanitizer, &extracted))
        })
        .await;

        match outcome {
            Ok(Ok(sanitized)) => {
                return Some(Article {
                    url:    item.url,
                    title:  item.title,
                    author: item.author,
                    date:   item.date,
                    html:   Some(sanitized),
                });
            }
            Ok(Err(html)) => html,
            Err(_) => String::new(), // JoinError: Readability below fails on the empty page
        }
    } else {
        html
    };

    let url_str = item.url.clone();

    // Article contains StrTendril (!Send), so convert to owned types inside
    // the blocking thread before returning across the thread boundary.
    let readability_span = tracing::info_span!("readability");
    let parse_result = tokio::task::spawn_blocking(move || {
        let extracted = {
            let _enter = readability_span.enter();
            crate::profile::cpu_timed(|| {
                let html = crate::sanitize::sanitize_data_attrs(&html);
                Readability::new(html, Some(&url_str), None)
                    .and_then(|mut r| r.parse())
                    .map(|a| (a.title, a.byline, a.published_time, a.content.to_string()))
            })
        };
        extracted.map(|(title, byline, published_time, content)| {
            let _span = tracing::info_span!("sanitize_html").entered();
            (title, byline, published_time, sanitize_html(&sanitizer, &content))
        })
    })
    .await
    .ok()         // JoinError → None
    .and_then(|r| r.ok()); // ReadabilityError → None

    // Readability failure: still return Some so the URL is cached and not
    // re-fetched on every run. The EPUB chapter will have an empty body.
    Some(match parse_result {
        Some((title, byline, published_time, content)) => Article {
            url: item.url,
            title: Some(title).filter(|t| !t.is_empty()).or(item.title),
            author: byline.or(item.author),
            date: published_time.as_deref().and_then(parse_date).or(item.date),
            html: Some(content),
        },
        None => {
            log.println(&format!(
                "Readability failed ({}), caching with no content", item.url
            ));
            Article {
                url: item.url,
                title: item.title,
                author: item.author,
                date: item.date,
                html: None,
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use httpmock::prelude::*;
    use crate::sanitize::build_sanitizer;

    // ── parse_date ────────────────────────────────────────────────────────────

    #[test]
    fn parse_date_rfc3339() {
        let dt = parse_date("2024-01-15T12:00:00Z").unwrap();
        assert_eq!(dt.format("%Y-%m-%d").to_string(), "2024-01-15");
    }

    #[test]
    fn parse_date_rfc2822() {
        let dt = parse_date("Mon, 15 Jan 2024 12:00:00 +0000").unwrap();
        assert_eq!(dt.format("%Y-%m-%d").to_string(), "2024-01-15");
    }

    #[test]
    fn parse_date_invalid_returns_none() {
        assert!(parse_date("not a date").is_none());
        assert!(parse_date("").is_none());
        assert!(parse_date("2024-99-99").is_none());
    }

    // ── scrape_article ────────────────────────────────────────────────────────

    #[tokio::test]
    async fn scrape_article_caches_url_on_http_error_status() {
        // HTTP 500 is not a network error: the client returns Ok(resp) with status 500.
        // scrape_article should still return Some so the URL is cached and not
        // re-fetched on every run; the article will have no html content.
        let server = MockServer::start();
        server.mock(|when, then| {
            when.method(GET).path("/article");
            then.status(500);
        });
        let http = Http::new(wreq::Client::new());
        let sanitizer = build_sanitizer();
        let item = crate::model::FeedItem {
            url: server.url("/article"),
            title: Some("Test".to_string()),
            author: None,
            date: None,
            content: None,
        };
        let result = scrape_article(
            &http, item, sanitizer, &Semaphore::new(1),
            LogSink::new("", None), None, None,
        ).await;
        assert!(result.is_some(), "URL should be cached even on HTTP error status");
        assert!(result.unwrap().html.is_none(), "html should be empty on failed extraction");
    }

    #[tokio::test]
    async fn scrape_article_returns_some_on_success() {
        let html = r#"<!DOCTYPE html>
<html>
<head><title>Test Article</title></head>
<body>
<article>
<h1>Test Article Title</h1>
<p>This is the article content. It has enough text to pass the Readability threshold for extraction. More text here to ensure it is long enough to be considered readable content by the algorithm.</p>
</article>
</body>
</html>"#;
        let server = MockServer::start();
        server.mock(|when, then| {
            when.method(GET).path("/article");
            then.status(200)
                .header("content-type", "text/html")
                .body(html);
        });
        let http = Http::new(wreq::Client::new());
        let sanitizer = build_sanitizer();
        let item = crate::model::FeedItem {
            url: server.url("/article"),
            title: Some("Test Article Title".to_string()),
            author: None,
            date: None,
            content: None,
        };
        let result = scrape_article(
            &http, item, sanitizer, &Semaphore::new(1),
            LogSink::new("", None), None, None,
        ).await;
        // Should return Some regardless of whether readability extraction succeeded —
        // the URL is always cached even on readability failure.
        assert!(result.is_some());
        let article = result.unwrap();
        assert!(!article.url.is_empty());
    }

    // ── article_from_feed ─────────────────────────────────────────────────────

    #[tokio::test]
    async fn article_from_feed_sanitizes_without_network() {
        let item = crate::model::FeedItem {
            url: "https://example.com/a".to_string(),
            title: Some("Feed Title".to_string()),
            author: Some("Feed Author".to_string()),
            date: None,
            content: None,
        };
        let html = r#"<p data-track="x">Hello <b>world</b></p><script>alert(1)</script><div class="ad">Buy</div>"#;
        let remove = Some(Arc::new(vec![".ad".to_string()]));
        let article = article_from_feed(item, html.to_string(), build_sanitizer(), &Semaphore::new(1), remove).await;
        assert_eq!(article.title.as_deref(), Some("Feed Title"));
        assert_eq!(article.author.as_deref(), Some("Feed Author"));
        let body = article.html.expect("sanitized body");
        assert!(body.contains("Hello <b>world</b>"), "{body}");
        assert!(!body.contains("script") && !body.contains("alert"), "{body}");
        assert!(!body.contains("data-track"), "{body}");
        assert!(!body.contains("Buy"), "{body}");
    }

    // ── relative image URLs ───────────────────────────────────────────────────

    const RELATIVE_IMGS: &str = r#"<div id="body"><p>Text <a href="/wiki/Other">link</a></p>
<img src="//cdn.example.com/a.jpg?x=1&amp;y=2"><img src="/img/b.png"><img src="c.png">
<img src="https://other.example/d.png"><img src="data:image/png;base64,AAAA"><img src=""></div>"#;

    fn image_urls(article: &Article) -> Vec<String> {
        Document::fragment(article.html.as_deref().unwrap())
            .select("img[src]").iter()
            .map(|img| img.attr("src").unwrap().to_string())
            .collect()
    }

    /// Wikipedia writes `src="//upload…"`; the sanitizer drops relative URLs,
    /// so they must be absolute before it runs.
    #[tokio::test]
    async fn selector_extraction_keeps_relative_images() {
        let server = MockServer::start();
        server.mock(|when, then| {
            when.method(GET).path("/wiki/page");
            then.status(200).body(format!("<html><body>{RELATIVE_IMGS}</body></html>"));
        });
        let item = FeedItem { url: server.url("/wiki/page"), title: None, author: None, date: None, content: None };
        let article = scrape_article(
            &Http::new(wreq::Client::new()), item, build_sanitizer(), &Semaphore::new(1), LogSink::new("", None),
            Some(Arc::new(vec!["#body".to_string()])), None,
        ).await.unwrap();
        assert_eq!(image_urls(&article), [
            "http://cdn.example.com/a.jpg?x=1&y=2".to_string(),
            server.url("/img/b.png"),
            server.url("/wiki/c.png"),
            "https://other.example/d.png".to_string(),
        ]);
        assert!(!article.html.unwrap().contains("href="), "relative links are still dropped");
    }

    #[tokio::test]
    async fn feed_content_keeps_relative_images() {
        for remove in [None, Some(Arc::new(vec![".ad".to_string()]))] {
            let item = FeedItem {
                url: "https://example.com/wiki/page".into(), title: None, author: None, date: None, content: None,
            };
            let article = article_from_feed(
                item, RELATIVE_IMGS.to_string(), build_sanitizer(), &Semaphore::new(1), remove,
            ).await;
            assert_eq!(image_urls(&article), [
                "https://cdn.example.com/a.jpg?x=1&y=2",
                "https://example.com/img/b.png",
                "https://example.com/wiki/c.png",
                "https://other.example/d.png",
            ]);
        }
    }
}
