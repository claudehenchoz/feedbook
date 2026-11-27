//! The concurrent article stage: scrape each new feed item, then download that
//! article's images, with bounded parallelism at both levels.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use ammonia::Builder;
use futures::StreamExt;
use tokio::sync::Semaphore;
use tracing::Instrument as _;
use crate::config::{Concurrency, ResolvedFeedConfig};
use crate::feed::FeedItem;
use crate::images::{self, ImageRef};
use crate::log::LogSink;
use crate::model::{Article, ProcessedImage};
use crate::sanitize;
use crate::scraper;
use crate::throttle::{self, HostTimes};

/// One freshly scraped article plus the images downloaded for it.
pub type Scraped = (Article, Vec<ProcessedImage>);

pub struct ArticlePipeline<'a> {
    cfg:               &'a ResolvedFeedConfig,
    client:            &'a wreq::Client,
    log:               &'a LogSink,
    concurrency:       Concurrency,
    host_times:        HostTimes,
    sanitizer:         Arc<Builder<'static>>,
    /// Global cap on in-flight image downloads + processing.
    image_sem:         Semaphore,
    /// Image keys already cached or claimed by another article in this run.
    seen_images:       Mutex<HashSet<String>>,
    content_selectors: Option<Arc<Vec<String>>>,
    remove_selectors:  Option<Arc<Vec<String>>>,
}

impl<'a> ArticlePipeline<'a> {
    /// `cached_images` are keys already in the cache; they are never re-downloaded.
    pub fn new(
        cfg: &'a ResolvedFeedConfig,
        client: &'a wreq::Client,
        log: &'a LogSink,
        concurrency: Concurrency,
        cached_images: HashSet<String>,
    ) -> Self {
        Self {
            cfg,
            client,
            log,
            concurrency,
            host_times:        throttle::new_host_times(),
            sanitizer:         sanitize::build_sanitizer(),
            image_sem:         Semaphore::new(concurrency.images),
            seen_images:       Mutex::new(cached_images),
            content_selectors: cfg.content_selectors.clone().map(Arc::new),
            remove_selectors:  cfg.remove_selectors.clone().map(Arc::new),
        }
    }

    /// Processes `items` (up to `concurrency.articles` at a time). Items whose
    /// page could not be fetched at all are dropped; extraction failures are
    /// kept with `html: None` so they are cached and not retried every run.
    pub async fn run(&self, items: Vec<FeedItem>) -> Vec<Scraped> {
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

    async fn process(&self, item: FeedItem) -> Option<Scraped> {
        let item_url = item.url.clone();
        let article = scraper::scrape_article(
            self.client, item, self.sanitizer.clone(), &self.host_times, self.log.clone(),
            self.content_selectors.clone(), self.remove_selectors.clone(),
        ).await;

        let label = article.as_ref().and_then(|a| a.title.as_deref()).unwrap_or(&item_url);
        self.log.println(&format!("Article: {}", label));

        let article = article?;
        let images = self.download_images(&article).await;
        Some((article, images))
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
                self.client, r.url, self.cfg.max_image_width,
                &self.host_times, &self.image_sem, self.log.clone(),
            ))
            .buffer_unordered(self.concurrency.images)
            .filter_map(|r| async move { r })
            .collect()
            .await
    }
}
