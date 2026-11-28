//! Business rules, free of I/O: which feed items to scrape, when an EPUB is
//! up to date, how outputs are named and fingerprinted. Orchestration (run.rs)
//! fetches the inputs and acts on the answers.

use std::collections::HashSet;
use std::path::PathBuf;
use crate::config::ResolvedFeedConfig;
use crate::model::{Article, FeedItem};

/// Feed items to scrape: the first `limit` items, minus those already cached
/// (unless `force`).
pub fn select_new_items(mut items: Vec<FeedItem>, cached_urls: &HashSet<String>, cfg: &ResolvedFeedConfig) -> Vec<FeedItem> {
    if let Some(n) = cfg.limit {
        items.truncate(n);
    }
    items.into_iter().filter(|item| cfg.force || !cached_urls.contains(&item.url)).collect()
}

/// Rebuild decision: returns the previous output path when it was built from the
/// same fingerprint and still exists (so the rebuild can be skipped).
pub fn up_to_date_output(
    previous: Option<(String, String)>,
    fingerprint: &str,
    exists: impl Fn(&str) -> bool,
) -> Option<String> {
    previous.filter(|(fp, path)| fp == fingerprint && exists(path)).map(|(_, path)| path)
}

/// Where the EPUB for this feed is written.
pub fn output_path(cfg: &ResolvedFeedConfig, feed_title: &str) -> PathBuf {
    let file = file_name(feed_title, cfg.kobo);
    match &cfg.outfolder {
        Some(folder) => PathBuf::from(folder).join(file),
        None => file,
    }
}

/// Identifies the EPUB content. Excludes the feed date on purpose: some feeds
/// (e.g. The Guardian) bump it on every request even when nothing changed.
pub fn compute_fingerprint(feed_title: &str, articles: &[Article], cfg: &ResolvedFeedConfig) -> String {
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
    // Only hashed when on, so fingerprints of existing outputs stay valid.
    if cfg.feed_content {
        h.update(b"feed_content=true\n");
    }
    hex::encode(h.finalize())
}

/// Output file name: slugified title + `.epub` / `.kepub.epub` (an external contract).
fn file_name(feed_title: &str, kobo: bool) -> PathBuf {
    let slug: String = feed_title
        .to_lowercase()
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { '-' })
        .collect::<String>()
        .split('-')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    let slug = if slug.is_empty() {
        "feed".to_string()
    } else {
        slug
    };
    let ext = if kobo { "kepub.epub" } else { "epub" };
    PathBuf::from(format!("{}.{}", slug, ext))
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
            feed_content: false,
            report_times: false,
        }
    }

    fn make_article(url: &str) -> Article {
        Article { url: url.to_string(), title: None, author: None, date: None, html: None }
    }

    // ── file_name ────────────────────────────────────────────────────────────

    #[test]
    fn derive_output_path_simple() {
        let path = file_name("My Feed", false);
        assert_eq!(path, PathBuf::from("my-feed.epub"));
    }

    #[test]
    fn derive_output_path_kobo() {
        let path = file_name("My Feed", true);
        assert_eq!(path, PathBuf::from("my-feed.kepub.epub"));
    }

    #[test]
    fn derive_output_path_collapses_separators() {
        let path = file_name("Hello -- World", false);
        assert_eq!(path, PathBuf::from("hello-world.epub"));
    }

    #[test]
    fn derive_output_path_empty_title_uses_feed() {
        let path = file_name("", false);
        assert_eq!(path, PathBuf::from("feed.epub"));
    }

    #[test]
    fn derive_output_path_special_chars_stripped() {
        let path = file_name("Tech & Science!", false);
        assert_eq!(path, PathBuf::from("tech-science.epub"));
    }

    /// Contract: fingerprints must stay byte-identical across releases, or every
    /// user's next run rebuilds every EPUB. This value was computed by the
    /// pre-refactor implementation.
    #[test]
    fn fingerprint_value_is_stable() {
        let articles = vec![make_article("https://example.com/a"), make_article("https://example.com/b")];
        assert_eq!(compute_fingerprint("My Feed", &articles, &make_cfg()), FINGERPRINT_GOLDEN);
    }

    #[test]
    fn fingerprint_changes_with_feed_content() {
        let articles = vec![make_article("https://example.com/a")];
        let mut cfg = make_cfg();
        let off = compute_fingerprint("My Feed", &articles, &cfg);
        cfg.feed_content = true;
        assert_ne!(off, compute_fingerprint("My Feed", &articles, &cfg));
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
        FeedItem { url: url.to_string(), title: None, author: None, date: None, content: None }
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
