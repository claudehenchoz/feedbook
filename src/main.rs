mod cache;
mod cli;
mod config;
mod cover;
mod epub;
mod error;
mod feed;
mod images;
mod log;
mod profile;
mod sanitize;
mod scraper;
mod throttle;
mod util;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use clap::Parser;
use cli::Args;
use config::{RawDefaults, RawFeed, ResolvedFeedConfig};
use error::AppError;
use futures::StreamExt;
use log::LogSink;
use tokio::sync::{Mutex, Semaphore};

#[derive(Clone, Copy)]
struct Concurrency {
    feeds:    usize,
    articles: usize,
    images:   usize,
}

fn auto_concurrency() -> Concurrency {
    let mut sys = sysinfo::System::new();
    sys.refresh_memory();
    let avail_mb = sys.available_memory() / 1024 / 1024;
    let cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);

    if avail_mb < 300 {
        Concurrency { feeds: 2, articles: 2, images: 2 }
    } else if avail_mb < 800 {
        Concurrency { feeds: 3, articles: 3, images: 4 }
    } else if cores >= 4 {
        Concurrency { feeds: 5, articles: 5, images: 8 }
    } else {
        Concurrency { feeds: 3, articles: 4, images: 6 }
    }
}

/// Returns the hostname of `url` (e.g. `hnrss.org`) for use as a log line prefix.
fn feed_log_prefix(url: &str) -> String {
    url::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned))
        .unwrap_or_else(|| url.to_owned())
}

fn resolve_db_path(cfg: &ResolvedFeedConfig) -> Result<PathBuf, AppError> {
    match &cfg.dbpath {
        None => cache::db_path(),
        Some(p) => {
            let p = PathBuf::from(p);
            Ok(if p.is_dir() { p.join("feedbook.sql") } else { p })
        }
    }
}

fn compute_fingerprint(
    feed_title: &str,
    articles: &[scraper::ScrapedArticle],
    cfg: &ResolvedFeedConfig,
) -> String {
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

enum FeedOutcome {
    Updated { new_articles: usize },
    Skipped,
}

async fn run_feed(
    cfg: &ResolvedFeedConfig,
    client: &wreq::Client,
    log_file: Option<log::LogFile>,
    concurrency: Concurrency,
) -> Result<FeedOutcome, AppError> {
    let db_path = resolve_db_path(cfg)?;
    let mut conn = cache::open_db(&db_path)?;
    let run_log = LogSink::new(feed_log_prefix(&cfg.url)).with_file_opt(log_file.clone());

    // Per-feed prune (TTL + per-feed cap)
    cache::prune(&conn, &cfg.url)?;
    let cached_urls: HashSet<String> = cache::get_cached_urls(&conn, &cfg.url)?;

    let cached_headers = cache::get_feed_headers(&conn, &cfg.url)?;
    let cached_etag = cached_headers.as_ref().and_then(|h| h.etag.as_deref());
    let cached_lm   = cached_headers.as_ref().and_then(|h| h.last_modified.as_deref());

    let feed::FetchOutcome { feed: feed_result, etag: new_etag, last_modified: new_lm } = {
        let _span = tracing::info_span!("feed_fetch").entered();
        feed::fetch_feed(client, &cfg.url, cached_etag, cached_lm).await?
    };
    let not_modified = feed_result.is_none();

    let (feed_title, feed_date, mut feed_items, feed_link) = match feed_result {
        Some(data) => {
            let title = cfg.name.clone().unwrap_or_else(|| data.title.clone());
            cache::store_feed_headers(&conn, &cfg.url, &cache::FeedHeaders {
                etag:          new_etag.or_else(|| cached_etag.map(str::to_owned)),
                last_modified: new_lm.or_else(|| cached_lm.map(str::to_owned)),
                feed_title:    Some(data.title.clone()),
                feed_date:     data.date.map(|d| d.to_rfc3339()),
                feed_link:     data.link.clone(),
            })?;
            (title, data.date, data.items, data.link)
        }
        None => {
            let link  = cached_headers.as_ref().and_then(|h| h.feed_link.clone());
            let title = cfg.name.clone()
                .or_else(|| cached_headers.as_ref().and_then(|h| h.feed_title.clone()))
                .unwrap_or_else(|| "Feed".to_string());
            let date = cached_headers.as_ref()
                .and_then(|h| h.feed_date.as_deref())
                .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                .map(|dt| dt.with_timezone(&chrono::Utc));
            (title, date, vec![], link)
        }
    };
    run_log.println(&format!("Feed: {}{}", feed_title, if not_modified { " (unchanged)" } else { "" }));

    if let Some(n) = cfg.limit {
        feed_items.truncate(n);
    }

    let to_fetch: Vec<_> = feed_items
        .into_iter()
        .filter(|item| cfg.force || !cached_urls.contains(&item.url))
        .collect();

    // ── Shared pipeline state ─────────────────────────────────────────────────

    let host_times = throttle::new_host_times();
    let image_sem  = Arc::new(Semaphore::new(concurrency.images));
    let sanitizer  = sanitize::build_sanitizer();

    let cached_sha1s: HashSet<String> = if cfg.no_images {
        HashSet::new()
    } else {
        cache::get_cached_image_sha1s(&conn)?
    };
    let seen_sha1s = Arc::new(Mutex::new(cached_sha1s));

    // ── Cover template cache check ────────────────────────────────────────────

    // Use cfg.name as the cover title if provided, otherwise derive from URL
    let domain_title = cfg.name.clone().unwrap_or_else(|| util::extract_domain_title(&cfg.url));

    // Key covers by feed URL + name only (no date) so the expensive template is
    // reused across runs; only the date/time overlay is re-applied each time.
    let template_key         = format!("{}|{}", cfg.url, cfg.name.as_deref().unwrap_or(""));
    let cover_template_cache = cache::get_cached_cover(&conn, &template_key)?;
    let had_cached_template  = cover_template_cache.is_some();

    // ── Arm A: per-article scrape → per-article image download ───────────────

    let img_concurrency     = concurrency.images;
    let article_concurrency = concurrency.articles;

    let no_images = cfg.no_images;
    let max_w     = cfg.max_image_width;
    let content_selectors: Option<Arc<Vec<String>>> =
        cfg.content_selectors.as_ref().map(|v| Arc::new(v.clone()));
    let remove_selectors: Option<Arc<Vec<String>>> =
        cfg.remove_selectors.as_ref().map(|v| Arc::new(v.clone()));

    let pipeline_result: Vec<(scraper::ScrapedArticle, Vec<images::ProcessedImage>)> = {
        use tracing::Instrument as _;
        let run_log           = run_log.clone();
        let client            = client.clone();
        let host_times        = host_times.clone();
        let image_sem         = image_sem.clone();
        let seen_sha1s        = seen_sha1s.clone();
        let sanitizer         = sanitizer.clone();
        let content_selectors = content_selectors.clone();
        let remove_selectors  = remove_selectors.clone();
        async move {
            let results: Vec<(scraper::ScrapedArticle, Vec<images::ProcessedImage>)> =
                futures::stream::iter(to_fetch)
                    .map({
                        let run_log           = run_log.clone();
                        let client            = client.clone();
                        let host_times        = host_times.clone();
                        let image_sem         = image_sem.clone();
                        let seen_sha1s        = seen_sha1s.clone();
                        let sanitizer         = sanitizer.clone();
                        let content_selectors = content_selectors.clone();
                        let remove_selectors  = remove_selectors.clone();
                        move |item| {
                            let run_log           = run_log.clone();
                            let client            = client.clone();
                            let host_times        = host_times.clone();
                            let image_sem         = image_sem.clone();
                            let seen_sha1s        = seen_sha1s.clone();
                            let sanitizer         = sanitizer.clone();
                            let content_selectors = content_selectors.clone();
                            let remove_selectors  = remove_selectors.clone();
                            let article_span = tracing::info_span!("article", url = %item.url);
                            async move {
                                let item_url = item.url.clone();
                                let maybe_article = scraper::scrape_article(
                                    &client, item, sanitizer, &host_times, run_log.clone(),
                                    content_selectors, remove_selectors,
                                ).await;

                                let label = maybe_article.as_ref()
                                    .and_then(|a| a.title.as_deref())
                                    .unwrap_or(&item_url);
                                run_log.println(&format!("Article: {}", label));

                                let article = maybe_article?;

                                // ── Per-article image pipeline ────────────
                                let article_images = if no_images || article.html.is_none() {
                                    vec![]
                                } else {
                                    let img_urls = {
                                        let _s = tracing::info_span!("extract_images").entered();
                                        images::extract_image_urls(
                                            article.html.as_deref().unwrap_or(""),
                                            &article.url,
                                        )
                                    };

                                    let to_download = {
                                        let mut seen = seen_sha1s.lock().await;
                                        img_urls
                                            .into_iter()
                                            .filter(|(_, u)| seen.insert(images::url_sha1(u)))
                                            .collect::<Vec<_>>()
                                    };

                                    futures::stream::iter(to_download)
                                        .map({
                                            let client     = client.clone();
                                            let host_times = host_times.clone();
                                            let image_sem  = image_sem.clone();
                                            let run_log    = run_log.clone();
                                            move |(raw_src, abs_url)| {
                                                let client     = client.clone();
                                                let host_times = host_times.clone();
                                                let image_sem  = image_sem.clone();
                                                let run_log    = run_log.clone();
                                                async move {
                                                    images::download_image(
                                                        &client, raw_src, abs_url,
                                                        max_w, &host_times, &image_sem,
                                                        run_log,
                                                    ).await
                                                }
                                            }
                                        })
                                        .buffer_unordered(img_concurrency)
                                        .filter_map(|r| async move { r })
                                        .collect::<Vec<_>>()
                                        .await
                                };

                                Some((article, article_images))
                            }.instrument(article_span)
                        }
                    })
                    .buffer_unordered(article_concurrency)
                    .filter_map(|r| async move { r })
                    .collect::<Vec<_>>()
                    .await;
            results
        }.instrument(tracing::info_span!("article_pipeline"))
    }.await;

    // ── Batch DB inserts (all on the main task — rusqlite is !Send) ───────────

    {
        let _span = tracing::info_span!("db_inserts").entered();
        let tx = conn.transaction()?;
        for (article, article_images) in &pipeline_result {
            for img in article_images {
                cache::insert_image(&*tx, img)?;
            }
            cache::insert_article(&*tx, &cfg.url, article)?;
        }
        tx.commit()?;
    }

    // ── Load from DB (respects limit) ────────────────────────────────────────

    let all_articles = {
        let _span = tracing::info_span!("db_load").entered();
        cache::load_articles(&conn, &cfg.url, cfg.limit)?
    };

    if all_articles.is_empty() {
        run_log.println("No articles found.");
        return Ok(FeedOutcome::Skipped);
    }

    // ── Compute output path (needed before skip check for the log message) ────

    let output_path_base = epub::derive_output_path(&feed_title, cfg.kobo);
    let output_path = if let Some(ref folder) = cfg.outfolder {
        PathBuf::from(folder).join(&output_path_base)
    } else {
        output_path_base
    };
    let output_display = output_path.display().to_string();

    // ── Fingerprint + skip check ──────────────────────────────────────────────

    let fingerprint = compute_fingerprint(&feed_title, &all_articles, cfg);
    if !cfg.force {
        if let Some((prev_fp, prev_path)) = cache::get_fingerprint(&conn, &cfg.url)? {
            if prev_fp == fingerprint && Path::new(&prev_path).exists() {
                run_log.println(&format!("Unchanged, skipping rebuild: {}", prev_path));
                return Ok(FeedOutcome::Skipped);
            }
        }
    }

    // ── Collect images referenced by the EPUB articles ────────────────────────

    let epub_images: HashMap<String, images::ProcessedImage> = if cfg.no_images {
        HashMap::new()
    } else {
        let sha1s: Vec<String> = {
            let mut seen: HashSet<String> = HashSet::new();
            all_articles
                .iter()
                .filter_map(|a| a.html.as_deref().zip(Some(a.url.as_str())))
                .flat_map(|(html, url)| images::extract_image_urls(html, url))
                .map(|(_, abs)| images::url_sha1(&abs))
                .filter(|s| seen.insert(s.clone()))
                .collect()
        };
        cache::load_images(&conn, &sha1s)?
            .into_iter()
            .map(|img| (img.url_sha1.clone(), img))
            .collect()
    };

    // ── Arm B: cover template (cached or generated) + date overlay ───────────
    // Favicon is spawned here, only when we're committed to building.

    let favicon_handle: Option<tokio::task::JoinHandle<Option<Vec<u8>>>> =
        if !had_cached_template {
            let client_favicon  = client.clone();
            let url_for_favicon = cfg.url.clone();
            let link_for_favicon = feed_link.clone();
            Some(tokio::spawn(async move {
                cover::fetch_favicon(&client_favicon, &url_for_favicon, link_for_favicon.as_deref()).await
            }))
        } else {
            None
        };

    // ── 1. Get or build the static template ──────────────────────────────────
    let template: cover::CoverTemplate = if let Some(cached) = cover_template_cache {
        run_log.println("Cover template cached");
        cover::CoverTemplate { width: cached.width, height: cached.height, rgba: cached.data }
    } else {
        let favicon = {
            let _span = tracing::info_span!("favicon_fetch").entered();
            if let Some(h) = favicon_handle { h.await.ok().flatten() } else { None }
        };

        run_log.println("Generating cover template...");

        let title_owned = domain_title;
        let cover_template_span = tracing::info_span!("cover_template");
        let tmpl = tokio::task::spawn_blocking(move || {
            let _enter = cover_template_span.enter();
            cover::generate_cover_template(&title_owned, favicon.as_deref())
        })
        .await
        .ok()
        .and_then(|r| r.ok());

        match tmpl {
            Some(t) => {
                let _ = cache::store_cover(&conn, &template_key, t.width, t.height, &t.rgba);
                t
            }
            None => return Ok(FeedOutcome::Skipped),
        }
    };

    // ── 2. Apply date/time overlay ────────────────────────────────────────────
    let cover_apply_span = tracing::info_span!("cover_apply");
    let cover_png = tokio::task::spawn_blocking(move || {
        let _enter = cover_apply_span.enter();
        cover::apply_date_to_cover(template, feed_date)
    })
    .await
    .ok()
    .and_then(|r| r.ok());

    run_log.println("Cover ready");

    // ── Build EPUB / KEPUB ────────────────────────────────────────────────────

    run_log.println(&format!("Building {} ({} articles)...",
        if cfg.kobo { "KEPUB" } else { "EPUB" }, all_articles.len()));

    if let Some(ref folder) = cfg.outfolder {
        std::fs::create_dir_all(PathBuf::from(folder))?;
    }
    let kobo = cfg.kobo;

    let epub_build_span = tracing::info_span!("epub_build");
    let epub_result = tokio::task::spawn_blocking(move || {
        let _enter = epub_build_span.enter();
        epub::build_epub(&feed_title, &all_articles, &epub_images, cover_png, &output_path, kobo)
    })
    .await
    .map_err(|e| AppError::Other(format!("EPUB task panicked: {e}")))?;

    epub_result?;

    run_log.println(&format!("Written: {}", output_display));

    cache::store_fingerprint(&conn, &cfg.url, &fingerprint, &output_display)?;

    Ok(FeedOutcome::Updated { new_articles: pipeline_result.len() })
}

fn print_run_report(outcomes: &[(String, Result<FeedOutcome, ()>)]) {
    let mut updated: Vec<(&str, usize)> = vec![];
    let mut skipped: Vec<&str>          = vec![];
    let mut errors:  Vec<&str>          = vec![];

    for (name, outcome) in outcomes {
        match outcome {
            Ok(FeedOutcome::Updated { new_articles }) => updated.push((name, *new_articles)),
            Ok(FeedOutcome::Skipped)                  => skipped.push(name),
            Err(_)                                    => errors.push(name),
        }
    }

    let mut parts: Vec<String> = vec![];

    if !updated.is_empty() {
        let n = updated.len();
        let detail: Vec<String> = updated.iter()
            .map(|(n, c)| format!("{} {} new", n, c))
            .collect();
        parts.push(format!("{} feed{} updated ({})", n, if n == 1 { "" } else { "s" }, detail.join(", ")));
    }
    if !skipped.is_empty() {
        let n = skipped.len();
        parts.push(format!("{} feed{} skipped ({})", n, if n == 1 { "" } else { "s" }, skipped.join(", ")));
    }
    if !errors.is_empty() {
        let n = errors.len();
        parts.push(format!("{} feed{} error ({})", n, if n == 1 { "" } else { "s" }, errors.join(", ")));
    }

    println!();
    println!("{}", if parts.is_empty() { "Nothing to do.".to_string() } else { parts.join(" · ") });
}

#[tokio::main]
async fn main() -> Result<(), AppError> {
    println!("Feedbook - v{}", env!("CARGO_PKG_VERSION"));

    let args = Args::parse();

    let (profile_layer, profile_handle) = profile::new_profile_layer();
    let _chrome_guard = if let Some(ref path) = args.trace {
        use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt};
        let (chrome_layer, guard) = tracing_chrome::ChromeLayerBuilder::new()
            .file(path.as_str())
            .build();
        tracing_subscriber::registry()
            .with(profile_layer)
            .with(chrome_layer)
            .init();
        Some(guard)
    } else {
        use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt};
        tracing_subscriber::registry()
            .with(profile_layer)
            .init();
        None
    };

    let config_result = config::load_config(args.config.as_deref())?;

    let log_enabled = args.log.unwrap_or(false)
        || config_result.as_ref()
            .and_then(|(rc, _)| rc.defaults.as_ref()?.log)
            .unwrap_or(false);

    let log_file: Option<log::LogFile> = if log_enabled {
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.to_path_buf()))
            .unwrap_or_else(|| PathBuf::from("."));
        let path = exe_dir.join("feedbook.log");
        match std::fs::OpenOptions::new().write(true).create(true).truncate(true).open(&path) {
            Ok(f) => Some(std::sync::Arc::new(std::sync::Mutex::new(std::io::BufWriter::new(f)))),
            Err(e) => {
                eprintln!("Warning: could not open log file {}: {e}", path.display());
                None
            }
        }
    } else {
        None
    };

    let (feeds_to_run, db_path): (Vec<ResolvedFeedConfig>, PathBuf) = match &config_result {
        None => {
            let url = args.url.clone().ok_or(AppError::NoUrl)?;
            let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
            let cfg = config::merge(&args, &RawDefaults::default(), &RawFeed::ad_hoc(url), &cwd);
            let db = resolve_db_path(&cfg)?;
            (vec![cfg], db)
        }
        Some((raw_config, config_path)) => {
            let config_dir = config_path.parent().unwrap_or(Path::new("."));
            let defaults = raw_config.defaults.as_ref().cloned().unwrap_or_default();

            let feeds: Vec<ResolvedFeedConfig> = if let Some(url) = &args.url {
                let feed = raw_config.feeds.iter().find(|f| &f.url == url);
                let f = feed.cloned().unwrap_or_else(|| RawFeed::ad_hoc(url.clone()));
                vec![config::merge(&args, &defaults, &f, config_dir)]
            } else {
                raw_config.feeds.iter()
                    .filter(|f| f.enabled.unwrap_or(true))
                    .map(|f| config::merge(&args, &defaults, f, config_dir))
                    .collect()
            };

            if feeds.is_empty() {
                println!("No feeds to process.");
                return Ok(());
            }

            let db = resolve_db_path(&feeds[0])?;
            (feeds, db)
        }
    };

    let mut concurrency = auto_concurrency();
    if let Some((ref raw_config, _)) = config_result {
        if let Some(ref rc) = raw_config.concurrency {
            if let Some(f) = rc.feeds    { concurrency.feeds    = f; }
            if let Some(a) = rc.articles { concurrency.articles = a; }
            if let Some(i) = rc.images   { concurrency.images   = i; }
        }
    }

    let client = wreq::Client::builder()
        .emulation(wreq_util::Emulation::Firefox139)
        .timeout(Duration::from_secs(10))
        .connect_timeout(Duration::from_secs(5))
        .build()?;

    cache::prune_images(&cache::open_db(&db_path)?)?;

    let any_report_times = args.report_times.unwrap_or(false)
        || feeds_to_run.iter().any(|f| f.report_times);

    let outcomes: Vec<(String, Result<FeedOutcome, ()>)> = futures::stream::iter(feeds_to_run)
        .map(|cfg| {
            let client = client.clone();
            let log_file = log_file.clone();
            async move {
                let name = cfg.name.clone()
                    .unwrap_or_else(|| util::extract_domain_title(&cfg.url));
                let outcome = match run_feed(&cfg, &client, log_file, concurrency).await {
                    Ok(o) => Ok(o),
                    Err(e) => {
                        eprintln!("{}: Error: {e}", feed_log_prefix(&cfg.url));
                        Err(())
                    }
                };
                (name, outcome)
            }
        })
        .buffer_unordered(concurrency.feeds)
        .collect::<Vec<_>>()
        .await;

    print_run_report(&outcomes);

    if any_report_times || args.trace.is_some() {
        profile_handle.print_summary();
    }

    Ok(())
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
            dbpath: None,
            kobo: true,
            outfolder: None,
            content_selectors: None,
            remove_selectors: None,
            report_times: false,
        }
    }

    fn make_article(url: &str) -> scraper::ScrapedArticle {
        scraper::ScrapedArticle {
            url: url.to_string(),
            title: None,
            author: None,
            date: None,
            html: None,
        }
    }

    #[test]
    fn fingerprint_same_input_stable() {
        let cfg = make_cfg();
        let articles = vec![make_article("https://example.com/a"), make_article("https://example.com/b")];
        let fp1 = compute_fingerprint("My Feed", &articles, &cfg);
        let fp2 = compute_fingerprint("My Feed", &articles, &cfg);
        assert_eq!(fp1, fp2);
    }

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
        let articles2 = vec![
            make_article("https://example.com/a"),
            make_article("https://example.com/b"),
        ];
        let fp1 = compute_fingerprint("My Feed", &articles1, &cfg);
        let fp2 = compute_fingerprint("My Feed", &articles2, &cfg);
        assert_ne!(fp1, fp2);
    }

    #[test]
    fn fingerprint_kobo_toggle_changes() {
        let mut cfg1 = make_cfg();
        cfg1.kobo = true;
        let mut cfg2 = make_cfg();
        cfg2.kobo = false;
        let articles = vec![make_article("https://example.com/a")];
        let fp1 = compute_fingerprint("My Feed", &articles, &cfg1);
        let fp2 = compute_fingerprint("My Feed", &articles, &cfg2);
        assert_ne!(fp1, fp2);
    }

    #[test]
    fn fingerprint_feed_date_ignored() {
        // feed_date is intentionally excluded — feeds like The Guardian update it on
        // every request even when no articles change, which would defeat skip detection.
        let cfg = make_cfg();
        let articles = vec![make_article("https://example.com/a")];
        let fp1 = compute_fingerprint("My Feed", &articles, &cfg);
        let fp2 = compute_fingerprint("My Feed", &articles, &cfg);
        assert_eq!(fp1, fp2);
    }

    #[test]
    fn fingerprint_content_selectors_change() {
        let articles = vec![make_article("https://example.com/a")];
        let mut cfg1 = make_cfg();
        cfg1.content_selectors = None;
        let mut cfg2 = make_cfg();
        cfg2.content_selectors = Some(vec!["article".to_string()]);
        let fp1 = compute_fingerprint("My Feed", &articles, &cfg1);
        let fp2 = compute_fingerprint("My Feed", &articles, &cfg2);
        assert_ne!(fp1, fp2);
    }
}
