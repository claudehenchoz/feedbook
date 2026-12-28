//! Per-feed orchestration: one `run_feed` call processes one feed end to end.
//!
//! Steps: conditional feed fetch → new items → article pipeline → cache →
//! fingerprint skip check → embedded images → cover → EPUB → Kobo thumbnails. The decisions
//! themselves live in `policy.rs`; this module only gathers inputs and acts.
//! All DB access stays on this task (the cache connection is `!Send`).

use std::collections::{HashMap, HashSet};
use std::path::Path;
use chrono::{DateTime, Utc};
use tracing::Instrument as _;
use crate::cache::{self, Db};
use crate::config::{Concurrency, ResolvedFeedConfig};
use crate::cover::{self, CoverContent};
use crate::epub;
use crate::error::AppError;
use crate::favicon;
use crate::feed;
use crate::hostname;
use crate::model::FeedItem;
use crate::images;
use crate::kobo;
use crate::log::LogSink;
use crate::model::{Article, CoverIcon, ProcessedImage};
use crate::nickel;
use crate::pipeline::ArticlePipeline;
use crate::policy;
use crate::progress::{FeedProgress, Stage};

pub enum FeedOutcome {
    Updated { new_articles: usize, missed: usize },
    Skipped { missed: usize },
}
// `missed`: new articles that could not be downloaded; the next run tries again.

pub async fn run_feed(
    cfg: &ResolvedFeedConfig,
    db_path: &Path,
    client: &wreq::Client,
    log: LogSink,
    progress: &FeedProgress,
    concurrency: Concurrency,
    cpu_sem: &tokio::sync::Semaphore,
) -> Result<FeedOutcome, AppError> {
    progress.set(Stage::Checking);
    let mut conn = cache::open_db(db_path)?;
    cache::prune_feed(&conn, &cfg.url)?;

    let feed = fetch_feed_state(&conn, client, cfg).await?;
    log.println(&format!("Feed: {}{}", feed.title, if feed.not_modified { " (unchanged)" } else { "" }));

    // ── Scrape new articles (+ their images) and cache them ──────────────────
    let to_fetch = policy::select_new_items(feed.items, &cache::get_cached_urls(&conn, &cfg.url)?, cfg);
    // With new articles a rebuild is certain, so the cover icon (favicon
    // discovery on a cold cache) is prepared while they download instead of afterwards.
    let wanted = to_fetch.len();
    let (scraped, early_icon) = if to_fetch.is_empty() {
        (vec![], None)
    } else {
        let cached_images = if cfg.no_images { HashSet::new() } else { cache::get_cached_image_sha1s(&conn)? };
        let pipeline = ArticlePipeline::new(cfg, client, &log, progress, concurrency, cached_images, cpu_sem);
        let (scraped, icon) = tokio::join!(
            pipeline.run(to_fetch),
            cover_icon(&conn, client, cfg, feed.link.as_deref(), &log),
        );
        (scraped, Some(icon))
    };
    {
        let _span = tracing::info_span!("db_inserts").entered();
        cache::store_scraped(&mut conn, &cfg.url, &scraped)?;
    }
    let missed = wanted - scraped.len();
    // Only now: had the validators been stored before the articles, a run that
    // was stopped or lost its connection would get "not modified" next time and
    // never fetch the rest.
    if let Some(mut headers) = feed.new_headers {
        if missed > 0 {
            headers.etag = None;
            headers.last_modified = None;
        }
        cache::store_feed_headers(&conn, &cfg.url, &headers)?;
    }

    // ── Decide whether the EPUB needs rebuilding ─────────────────────────────
    let articles = {
        let _span = tracing::info_span!("db_load").entered();
        cache::load_articles(&conn, &cfg.url, cfg.limit)?
    };
    if articles.is_empty() {
        log.println("No articles found.");
        return Ok(FeedOutcome::Skipped { missed });
    }

    let output_path = policy::output_path(cfg, &feed.title);
    let output_display = output_path.display().to_string();
    let fingerprint = policy::compute_fingerprint(&feed.title, &articles, cfg);
    if !cfg.force {
        let previous = cache::get_fingerprint(&conn, &cfg.url)?;
        if let Some(prev_path) = policy::up_to_date_output(previous, &fingerprint, |p| Path::new(p).exists()) {
            log.println(&format!("Unchanged, skipping rebuild: {}", prev_path));
            return Ok(FeedOutcome::Skipped { missed });
        }
    }

    progress.set(Stage::Building);

    // ── Assemble and write ───────────────────────────────────────────────────
    let epub_images = load_epub_images(&conn, cfg, &articles)?;

    let icon = match early_icon {
        Some(icon) => icon?,
        None => cover_icon(&conn, client, cfg, feed.link.as_deref(), &log).await?,
    };
    let cover_png = draw_cover(cfg, &articles, icon, feed.date).await;
    if cover_png.is_some() {
        log.println("Cover ready");
    }

    log.println(&format!("Building {} ({} articles)...",
        if cfg.kobo { "KEPUB" } else { "EPUB" }, articles.len()));
    if let Some(folder) = &cfg.outfolder {
        std::fs::create_dir_all(folder)?;
    }
    let title = feed.title;
    let kobo = cfg.kobo;
    let written_path = output_path.clone();
    let new_book = !output_path.exists();
    let span = tracing::info_span!("epub_build");
    tokio::task::spawn_blocking(move || {
        let _enter = span.enter();
        epub::build_epub(&title, &articles, &epub_images, cover_png, &output_path, kobo)
    })
    .await
    .map_err(|e| AppError::Other(format!("EPUB task panicked: {e}")))??;

    log.println(&format!("Written: {}", output_display));
    match kobo::clear_cover_thumbnails(&written_path) {
        Ok(0) => {}
        Ok(_) => log.println("Cleared cached cover thumbnails"),
        Err(e) => log.eprintln(&format!("Warning: could not clear cached cover thumbnails: {e}")),
    }
    // Even if there were no files: the pictures in memory outlive them.
    if kobo::on_device() && !new_book {
        nickel::drop_cached_covers().await;
    }
    cache::store_fingerprint(&conn, &cfg.url, &fingerprint, &output_display)?;

    Ok(FeedOutcome::Updated { new_articles: scraped.len(), missed })
}

/// What we know about the feed after a conditional GET: fresh data on 200,
/// cached title/date/link (and no items) on 304.
struct FeedState {
    title:        String,
    date:         Option<DateTime<Utc>>,
    link:         Option<String>,
    items:        Vec<FeedItem>,
    not_modified: bool,
    /// To be stored once the articles are.
    new_headers:  Option<cache::FeedHeaders>,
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
            let new_headers = Some(cache::FeedHeaders {
                etag:          fetched.etag.or_else(|| cached_etag.map(str::to_owned)),
                last_modified: fetched.last_modified.or_else(|| cached_lm.map(str::to_owned)),
                feed_title:    Some(data.title.clone()),
                feed_date:     data.date,
                feed_link:     data.link.clone(),
            });
            FeedState {
                title: cfg.name.clone().unwrap_or(data.title),
                date:  data.date,
                link:  data.link,
                items: data.items,
                not_modified: false,
                new_headers,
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
            new_headers: None,
        },
    })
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

/// The publication's icon at cover size, from cache or freshly discovered and
/// cached; that a site has none is cached too. Only database errors fail.
async fn cover_icon(
    conn: &Db,
    client: &wreq::Client,
    cfg: &ResolvedFeedConfig,
    feed_link: Option<&str>,
    log: &LogSink,
) -> Result<CoverIcon, AppError> {
    // The table held whole cover canvases under other keys in releases up to
    // 0.3.1; those rows expire by age.
    let key = format!("icon|{}", cfg.url);
    let cached = cache::get_cached_cover(conn, &key)?
        .and_then(|c| CoverIcon::from_raw(c.width, c.height, c.data));
    if let Some(icon) = cached {
        log.println("Cover template cached");
        return Ok(icon);
    }

    // Own task so a panic while scraping a third-party homepage degrades to
    // "no favicon" instead of failing the feed.
    let (client, url, link) = (client.clone(), cfg.url.clone(), feed_link.map(str::to_owned));
    let favicon = tokio::spawn(async move { favicon::fetch_favicon(&client, &url, link.as_deref()).await })
        .instrument(tracing::info_span!("favicon_fetch"))
        .await
        .ok()
        .flatten();
    log.println("Generating cover template...");

    let span = tracing::info_span!("cover_template");
    let icon = tokio::task::spawn_blocking(move || {
        let _enter = span.enter();
        favicon.and_then(|bytes| favicon::prepare_icon(&bytes))
    })
    .await
    .ok()
    .flatten()
    .unwrap_or_else(CoverIcon::missing);

    let _ = cache::store_cover(conn, &key, icon.side, icon.side, &icon.rgba);
    Ok(icon)
}

/// Draws the cover; `None` (EPUB without cover) if that fails.
async fn draw_cover(cfg: &ResolvedFeedConfig, articles: &[Article], icon: CoverIcon, date: Option<DateTime<Utc>>) -> Option<Vec<u8>> {
    let (identity, name) = (cfg.url.clone(), cfg.display_name());
    let fallback_name = hostname::domain_title(&cfg.url);
    let titles: Vec<String> = articles.iter().filter_map(|a| a.title.clone()).collect();
    let span = tracing::info_span!("cover_apply");
    tokio::task::spawn_blocking(move || {
        let _enter = span.enter();
        let titles: Vec<&str> = titles.iter().map(String::as_str).collect();
        cover::render_cover(&CoverContent {
            identity: &identity,
            name: &name,
            fallback_name: &fallback_name,
            date,
            titles: &titles,
            icon: Some(&icon),
        })
    })
    .await
    .ok()?
    .ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::progress::Board;
    use httpmock::prelude::*;

    /// Regression: the feed's ETag used to be stored before its articles were
    /// downloaded, so articles missed once were never fetched again.
    #[tokio::test]
    async fn validators_are_kept_only_when_no_article_was_missed() {
        let server = MockServer::start();
        let feed_of = |article_url: &str| format!(
            r#"<rss version="2.0"><channel><title>T</title><item><title>A</title><link>{article_url}</link></item></channel></rss>"#
        );
        server.mock(|when, then| {
            when.method(GET).path("/lost");
            // Nothing listens on port 1.
            then.status(200).header("ETag", "\"v1\"").body(feed_of("http://127.0.0.1:1/a"));
        });
        server.mock(|when, then| {
            when.method(GET).path("/good");
            then.status(200).header("ETag", "\"v1\"").body(feed_of(&server.url("/a")));
        });
        server.mock(|when, then| {
            when.method(GET).path("/a");
            then.status(200).body("<html><body><article><p>Text.</p></article></body></html>");
        });

        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("cache.sql");
        for (path, expected_missed, expected_etag) in [("/lost", 1, None), ("/good", 0, Some("\"v1\""))] {
            let cfg = ResolvedFeedConfig {
                url: server.url(path),
                name: None,
                limit: None,
                force: false,
                no_images: true,
                max_image_width: 460,
                kobo: true,
                outfolder: Some(dir.path().display().to_string()),
                content_selectors: Some(vec!["article".to_string()]),
                remove_selectors: None,
                feed_content: false,
                report_times: false,
            };
            // Known to have no icon, or favicon discovery would go to the network.
            cache::store_cover(&cache::open_db(&db_path).unwrap(), &format!("icon|{}", cfg.url), 0, 0, &[]).unwrap();
            let board = Board::new(["T".to_string()]);
            let outcome = run_feed(
                &cfg, &db_path, &wreq::Client::new(), LogSink::new("", None), &board.feed(0),
                Concurrency { feeds: 1, articles: 1, images: 1 }, &tokio::sync::Semaphore::new(1),
            ).await.unwrap();
            let missed = match outcome {
                FeedOutcome::Updated { missed, .. } | FeedOutcome::Skipped { missed } => missed,
            };
            assert_eq!(missed, expected_missed, "{path}");
            let headers = cache::get_feed_headers(&cache::open_db(&db_path).unwrap(), &cfg.url).unwrap().unwrap();
            assert_eq!(headers.etag.as_deref(), expected_etag, "{path}");
        }
    }
}
