//! Per-feed orchestration: one `run_feed` call processes one feed end to end.
//!
//! Steps: conditional feed fetch → new items → article pipeline → cache →
//! fingerprint skip check → embedded images → cover → EPUB.
//! All DB access stays on this task (the cache connection is `!Send`).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use chrono::{DateTime, Utc};
use tracing::Instrument as _;
use crate::cache::{self, Db};
use crate::config::{Concurrency, ResolvedFeedConfig};
use crate::cover::{self, CoverTemplate};
use crate::epub;
use crate::error::AppError;
use crate::feed::{self, FeedItem};
use crate::images;
use crate::log::LogSink;
use crate::model::{Article, ProcessedImage};
use crate::pipeline::ArticlePipeline;

pub enum FeedOutcome {
    Updated { new_articles: usize },
    Skipped,
}

pub async fn run_feed(
    cfg: &ResolvedFeedConfig,
    db_path: &Path,
    client: &wreq::Client,
    log: LogSink,
    concurrency: Concurrency,
) -> Result<FeedOutcome, AppError> {
    let mut conn = cache::open_db(db_path)?;
    cache::prune_feed(&conn, &cfg.url)?;

    let feed = fetch_feed_state(&conn, client, cfg).await?;
    log.println(&format!("Feed: {}{}", feed.title, if feed.not_modified { " (unchanged)" } else { "" }));

    // ── Scrape new articles (+ their images) and cache them ──────────────────
    let to_fetch = select_new_items(feed.items, &cache::get_cached_urls(&conn, &cfg.url)?, cfg);
    let cached_images = if cfg.no_images { HashSet::new() } else { cache::get_cached_image_sha1s(&conn)? };
    let scraped = ArticlePipeline::new(cfg, client, &log, concurrency, cached_images)
        .run(to_fetch)
        .await;
    {
        let _span = tracing::info_span!("db_inserts").entered();
        cache::store_scraped(&mut conn, &cfg.url, &scraped)?;
    }

    // ── Decide whether the EPUB needs rebuilding ─────────────────────────────
    let articles = {
        let _span = tracing::info_span!("db_load").entered();
        cache::load_articles(&conn, &cfg.url, cfg.limit)?
    };
    if articles.is_empty() {
        log.println("No articles found.");
        return Ok(FeedOutcome::Skipped);
    }

    let output_path = output_path(cfg, &feed.title);
    let output_display = output_path.display().to_string();
    let fingerprint = compute_fingerprint(&feed.title, &articles, cfg);
    if !cfg.force {
        let previous = cache::get_fingerprint(&conn, &cfg.url)?;
        if let Some(prev_path) = up_to_date_output(previous, &fingerprint, |p| Path::new(p).exists()) {
            log.println(&format!("Unchanged, skipping rebuild: {}", prev_path));
            return Ok(FeedOutcome::Skipped);
        }
    }

    // ── Assemble and write ───────────────────────────────────────────────────
    let epub_images = load_epub_images(&conn, cfg, &articles)?;

    let Some(template) = cover_template(&conn, client, cfg, feed.link.as_deref(), &log).await? else {
        return Ok(FeedOutcome::Skipped);
    };
    let cover_png = apply_cover_date(template, feed.date).await;
    log.println("Cover ready");

    log.println(&format!("Building {} ({} articles)...",
        if cfg.kobo { "KEPUB" } else { "EPUB" }, articles.len()));
    if let Some(folder) = &cfg.outfolder {
        std::fs::create_dir_all(folder)?;
    }
    let title = feed.title;
    let kobo = cfg.kobo;
    let span = tracing::info_span!("epub_build");
    tokio::task::spawn_blocking(move || {
        let _enter = span.enter();
        epub::build_epub(&title, &articles, &epub_images, cover_png, &output_path, kobo)
    })
    .await
    .map_err(|e| AppError::Other(format!("EPUB task panicked: {e}")))??;

    log.println(&format!("Written: {}", output_display));
    cache::store_fingerprint(&conn, &cfg.url, &fingerprint, &output_display)?;

    Ok(FeedOutcome::Updated { new_articles: scraped.len() })
}

/// What we know about the feed after a conditional GET: fresh data on 200,
/// cached title/date/link (and no items) on 304.
struct FeedState {
    title:        String,
    date:         Option<DateTime<Utc>>,
    link:         Option<String>,
    items:        Vec<FeedItem>,
    not_modified: bool,
}

async fn fetch_feed_state(conn: &Db, client: &wreq::Client, cfg: &ResolvedFeedConfig) -> Result<FeedState, AppError> {
    let cached = cache::get_feed_headers(conn, &cfg.url)?;
    let cached_etag = cached.as_ref().and_then(|h| h.etag.as_deref());
    let cached_lm   = cached.as_ref().and_then(|h| h.last_modified.as_deref());

    let fetched = feed::fetch_feed(client, &cfg.url, cached_etag, cached_lm)
        .instrument(tracing::info_span!("feed_fetch"))
        .await?;

    Ok(match fetched.feed {
        Some(data) => {
            cache::store_feed_headers(conn, &cfg.url, &cache::FeedHeaders {
                etag:          fetched.etag.or_else(|| cached_etag.map(str::to_owned)),
                last_modified: fetched.last_modified.or_else(|| cached_lm.map(str::to_owned)),
                feed_title:    Some(data.title.clone()),
                feed_date:     data.date,
                feed_link:     data.link.clone(),
            })?;
            FeedState {
                title: cfg.name.clone().unwrap_or(data.title),
                date:  data.date,
                link:  data.link,
                items: data.items,
                not_modified: false,
            }
        }
        None => FeedState {
            title: cfg.name.clone()
                .or_else(|| cached.as_ref().and_then(|h| h.feed_title.clone()))
                .unwrap_or_else(|| feed::DEFAULT_TITLE.to_string()),
            date: cached.as_ref().and_then(|h| h.feed_date),
            link: cached.as_ref().and_then(|h| h.feed_link.clone()),
            items: vec![],
            not_modified: true,
        },
    })
}

/// Feed items to scrape: the first `limit` items, minus those already cached
/// (unless `force`).
fn select_new_items(mut items: Vec<FeedItem>, cached_urls: &HashSet<String>, cfg: &ResolvedFeedConfig) -> Vec<FeedItem> {
    if let Some(n) = cfg.limit {
        items.truncate(n);
    }
    items.into_iter().filter(|item| cfg.force || !cached_urls.contains(&item.url)).collect()
}

/// Rebuild decision: returns the previous output path when it was built from the
/// same fingerprint and still exists (so the rebuild can be skipped).
fn up_to_date_output(
    previous: Option<(String, String)>,
    fingerprint: &str,
    exists: impl Fn(&str) -> bool,
) -> Option<String> {
    previous.filter(|(fp, path)| fp == fingerprint && exists(path)).map(|(_, path)| path)
}

fn output_path(cfg: &ResolvedFeedConfig, feed_title: &str) -> PathBuf {
    let file = epub::derive_output_path(feed_title, cfg.kobo);
    match &cfg.outfolder {
        Some(folder) => PathBuf::from(folder).join(file),
        None => file,
    }
}

/// Identifies the EPUB content. Excludes the feed date on purpose: some feeds
/// (e.g. The Guardian) bump it on every request even when nothing changed.
fn compute_fingerprint(feed_title: &str, articles: &[Article], cfg: &ResolvedFeedConfig) -> String {
    use sha1::{Digest, Sha1};
    let mut h = Sha1::new();
    h.update(b"v1\n");
    h.update(feed_title.as_bytes());
    h.update(b"\n");
    for article in articles {
        h.update(article.url.as_bytes());
        h.update(b"\x1f");
    }
    h.update(b"\x1e");
    h.update(format!("kobo={}\n", cfg.kobo).as_bytes());
    h.update(format!("no_images={}\n", cfg.no_images).as_bytes());
    h.update(format!("max_image_width={}\n", cfg.max_image_width).as_bytes());
    h.update(format!("content_selectors={:?}\n", cfg.content_selectors).as_bytes());
    h.update(format!("remove_selectors={:?}\n", cfg.remove_selectors).as_bytes());
    hex::encode(h.finalize())
}

/// Cached images referenced by `articles`, keyed by image key.
fn load_epub_images(conn: &Db, cfg: &ResolvedFeedConfig, articles: &[Article]) -> Result<HashMap<String, ProcessedImage>, AppError> {
    if cfg.no_images {
        return Ok(HashMap::new());
    }
    let mut seen = HashSet::new();
    let keys: Vec<String> = articles.iter()
        .filter_map(|a| a.html.as_deref().map(|html| images::image_refs(html, &a.url)))
        .flatten()
        .map(|r| r.key())
        .filter(|k| seen.insert(k.clone()))
        .collect();
    Ok(cache::load_images(conn, &keys)?
        .into_iter()
        .map(|img| (img.url_sha1.clone(), img))
        .collect())
}

/// The cover template from cache, or freshly rendered (favicon fetch + grid)
/// and cached. Keyed by feed URL + configured name only, so the expensive part
/// is reused across runs. `Ok(None)` if rendering failed (the feed is skipped).
async fn cover_template(
    conn: &Db,
    client: &wreq::Client,
    cfg: &ResolvedFeedConfig,
    feed_link: Option<&str>,
    log: &LogSink,
) -> Result<Option<CoverTemplate>, AppError> {
    let key = format!("{}|{}", cfg.url, cfg.name.as_deref().unwrap_or(""));
    let cached = cache::get_cached_cover(conn, &key)?
        .and_then(|c| CoverTemplate::from_raw(c.width, c.height, c.data));
    if let Some(template) = cached {
        log.println("Cover template cached");
        return Ok(Some(template));
    }

    // Own task so a panic while scraping a third-party homepage degrades to
    // "no favicon" instead of failing the feed.
    let (client, url, link) = (client.clone(), cfg.url.clone(), feed_link.map(str::to_owned));
    let favicon = tokio::spawn(async move { cover::fetch_favicon(&client, &url, link.as_deref()).await })
        .instrument(tracing::info_span!("favicon_fetch"))
        .await
        .ok()
        .flatten();
    log.println("Generating cover template...");

    let title = cfg.display_name();
    let span = tracing::info_span!("cover_template");
    let rendered = tokio::task::spawn_blocking(move || {
        let _enter = span.enter();
        cover::generate_cover_template(&title, favicon.as_deref())
    })
    .await;
    let Ok(Ok(template)) = rendered else {
        return Ok(None);
    };

    let _ = cache::store_cover(conn, &key, template.width, template.height, &template.rgba);
    Ok(Some(template))
}

/// Overlays the feed date; `None` (EPUB without cover) if encoding fails.
async fn apply_cover_date(template: CoverTemplate, date: Option<DateTime<Utc>>) -> Option<Vec<u8>> {
    let span = tracing::info_span!("cover_apply");
    tokio::task::spawn_blocking(move || {
        let _enter = span.enter();
        cover::apply_date_to_cover(template, date)
    })
    .await
    .ok()?
    .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_cfg() -> ResolvedFeedConfig {
        ResolvedFeedConfig {
            url: "https://example.com/feed".to_string(),
            name: None,
            limit: None,
            force: false,
            no_images: false,
            max_image_width: 460,
            kobo: true,
            outfolder: None,
            content_selectors: None,
            remove_selectors: None,
            report_times: false,
        }
    }

    fn make_article(url: &str) -> Article {
        Article { url: url.to_string(), title: None, author: None, date: None, html: None }
    }

    /// Contract: fingerprints must stay byte-identical across releases, or every
    /// user's next run rebuilds every EPUB. This value was computed by the
    /// pre-refactor implementation.
    #[test]
    fn fingerprint_value_is_stable() {
        let articles = vec![make_article("https://example.com/a"), make_article("https://example.com/b")];
        assert_eq!(compute_fingerprint("My Feed", &articles, &make_cfg()), FINGERPRINT_GOLDEN);
    }

    const FINGERPRINT_GOLDEN: &str = "3bb7c45ef0a22d34ecd8fe84820bdaf1a393cabf";

    #[test]
    fn fingerprint_different_article_order() {
        let cfg = make_cfg();
        let a = make_article("https://example.com/a");
        let b = make_article("https://example.com/b");
        let fp1 = compute_fingerprint("My Feed", &[a.clone(), b.clone()], &cfg);
        let fp2 = compute_fingerprint("My Feed", &[b, a], &cfg);
        assert_ne!(fp1, fp2);
    }

    #[test]
    fn fingerprint_adding_article_changes() {
        let cfg = make_cfg();
        let articles1 = vec![make_article("https://example.com/a")];
        let articles2 = vec![make_article("https://example.com/a"), make_article("https://example.com/b")];
        assert_ne!(compute_fingerprint("My Feed", &articles1, &cfg), compute_fingerprint("My Feed", &articles2, &cfg));
    }

    #[test]
    fn fingerprint_kobo_toggle_changes() {
        let mut cfg1 = make_cfg();
        cfg1.kobo = true;
        let mut cfg2 = make_cfg();
        cfg2.kobo = false;
        let articles = vec![make_article("https://example.com/a")];
        assert_ne!(compute_fingerprint("My Feed", &articles, &cfg1), compute_fingerprint("My Feed", &articles, &cfg2));
    }

    #[test]
    fn fingerprint_content_selectors_change() {
        let articles = vec![make_article("https://example.com/a")];
        let mut cfg1 = make_cfg();
        cfg1.content_selectors = None;
        let mut cfg2 = make_cfg();
        cfg2.content_selectors = Some(vec!["article".to_string()]);
        assert_ne!(compute_fingerprint("My Feed", &articles, &cfg1), compute_fingerprint("My Feed", &articles, &cfg2));
    }

    fn item(url: &str) -> FeedItem {
        FeedItem { url: url.to_string(), title: None, author: None, date: None }
    }

    #[test]
    fn select_new_items_applies_limit_before_cache_filter() {
        let mut cfg = make_cfg();
        cfg.limit = Some(2);
        let cached: HashSet<String> = ["https://e.x/a".to_string()].into();
        let picked = select_new_items(vec![item("https://e.x/a"), item("https://e.x/b"), item("https://e.x/c")], &cached, &cfg);
        let urls: Vec<&str> = picked.iter().map(|i| i.url.as_str()).collect();
        assert_eq!(urls, ["https://e.x/b"]);
    }

    #[test]
    fn select_new_items_force_refetches_cached() {
        let mut cfg = make_cfg();
        cfg.force = true;
        let cached: HashSet<String> = ["https://e.x/a".to_string()].into();
        assert_eq!(select_new_items(vec![item("https://e.x/a")], &cached, &cfg).len(), 1);
    }

    #[test]
    fn up_to_date_requires_same_fingerprint_and_existing_file() {
        let prev = || Some(("fp1".to_string(), "out.epub".to_string()));
        assert_eq!(up_to_date_output(prev(), "fp1", |_| true).as_deref(), Some("out.epub"));
        assert_eq!(up_to_date_output(prev(), "fp2", |_| true), None);
        assert_eq!(up_to_date_output(prev(), "fp1", |_| false), None);
        assert_eq!(up_to_date_output(None, "fp1", |_| true), None);
    }

    #[test]
    fn output_path_joins_outfolder() {
        let mut cfg = make_cfg();
        assert_eq!(output_path(&cfg, "My Feed"), PathBuf::from("my-feed.kepub.epub"));
        cfg.outfolder = Some("out".to_string());
        assert_eq!(output_path(&cfg, "My Feed"), PathBuf::from("out").join("my-feed.kepub.epub"));
    }
}
