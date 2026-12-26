//! The concurrent article stage: scrape each new feed item, then download that
//! article's images, with bounded parallelism at both levels.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use ammonia::Builder;
use futures::StreamExt;
use tokio::sync::Semaphore;
use tracing::Instrument as _;
use crate::config::{Concurrency, ResolvedFeedConfig};
use crate::model::FeedItem;
use crate::http::Http;
use crate::images::{self, ImageRef};
use crate::log::LogSink;
use crate::model::{Article, ProcessedImage};
use crate::progress::{FeedProgress, Stage};
use crate::sanitize;
use crate::scraper;

/// One freshly scraped article plus the images downloaded for it.
pub type Scraped = (Article, Vec<ProcessedImage>);

pub struct ArticlePipeline<'a> {
    cfg:               &'a ResolvedFeedConfig,
    /// Per-feed throttle: requests to one host within this feed are spaced.
    http:              Http,
    log:               &'a LogSink,
    progress:          &'a FeedProgress,
    concurrency:       Concurrency,
    sanitizer:         Arc<Builder<'static>>,
    /// Run-wide cap on concurrent CPU jobs: article extraction and image
    /// decoding (shared by all feeds).
    cpu_sem:           &'a Semaphore,
    /// Image keys already cached or claimed by another article in this run.
    seen_images:       Mutex<HashSet<String>>,
    content_selectors: Option<Arc<Vec<String>>>,
    remove_selectors:  Option<Arc<Vec<String>>>,
}

impl<'a> ArticlePipeline<'a> {
    /// `cached_images` are keys already in the cache; they are never re-downloaded.
    pub fn new(
        cfg: &'a ResolvedFeedConfig,
        client: &wreq::Client,
        log: &'a LogSink,
        progress: &'a FeedProgress,
        concurrency: Concurrency,
        cached_images: HashSet<String>,
        cpu_sem: &'a Semaphore,
    ) -> Self {
        Self {
            cfg,
            http:              Http::new(client.clone()),
            log,
            progress,
            concurrency,
            sanitizer:         sanitize::build_sanitizer(),
            cpu_sem,
            seen_images:       Mutex::new(cached_images),
            content_selectors: cfg.content_selectors.clone().map(Arc::new),
            remove_selectors:  cfg.remove_selectors.clone().map(Arc::new),
        }
    }

    /// Processes `items` (up to `concurrency.articles` at a time). Items whose
    /// page could not be fetched at all are dropped; extraction failures are
    /// kept with `html: None` so they are cached and not retried every run.
    pub async fn run(&self, items: Vec<FeedItem>) -> Vec<Scraped> {
        self.progress.set(Stage::Articles { done: 0, total: items.len() });
        futures::stream::iter(items)
            .map(|item| {
                let span = tracing::info_span!("article", url = %item.url);
                self.process(item).instrument(span)
            })
            .buffer_unordered(self.concurrency.articles)
            .filter_map(|r| async move { r })
            .collect()
            .instrument(tracing::info_span!("article_pipeline"))
            .await
    }

    async fn process(&self, mut item: FeedItem) -> Option<Scraped> {
        let item_url = item.url.clone();
        let embedded = if self.cfg.feed_content { item.content.take() } else { None };
        let article = match embedded {
            Some(html) => Some(scraper::article_from_feed(
                item, html, self.sanitizer.clone(), self.cpu_sem, self.remove_selectors.clone(),
            ).await),
            None => scraper::scrape_article(
                &self.http, item, self.sanitizer.clone(), self.cpu_sem, self.log.clone(),
                self.content_selectors.clone(), self.remove_selectors.clone(),
            ).await,
        };

        let label = article.as_ref().and_then(|a| a.title.as_deref()).unwrap_or(&item_url);
        self.log.println(&format!("Article: {}", label));

        let label = label.to_string();
        let scraped = match article {
            Some(article) => {
                let images = self.download_images(&article).await;
                Some((article, images))
            }
            None => None,
        };
        self.progress.article_done(&label);
        scraped
    }

    async fn download_images(&self, article: &Article) -> Vec<ProcessedImage> {
        let Some(html) = article.html.as_deref().filter(|_| !self.cfg.no_images) else {
            return vec![];
        };
        let refs = {
            let _s = tracing::info_span!("extract_images").entered();
            images::image_refs(html, &article.url)
        };
        let to_download: Vec<ImageRef> = {
            let mut seen = self.seen_images.lock().unwrap();
            refs.into_iter().filter(|r| seen.insert(r.key())).collect()
        };

        futures::stream::iter(to_download)
            .map(|r| images::download_image(
                &self.http, r.url, self.cfg.max_image_width,
                self.cpu_sem, self.log.clone(),
            ))
            .buffer_unordered(self.concurrency.images)
            .filter_map(|r| async move { r })
            .collect()
            .await
    }
}
