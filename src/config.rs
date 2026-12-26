//! Configuration: the TOML schema (an external contract, private to this module),
//! CLI > feed > defaults precedence, and resolution of everything a run needs
//! into a `RunPlan`. `plan_run` is the only entry point.

use std::path::{Path, PathBuf};
use serde::Deserialize;
use crate::cli::Args;
use crate::error::AppError;

#[derive(Debug, Deserialize, Default, Clone)]
#[serde(deny_unknown_fields)]
struct RawConcurrency {
    feeds:    Option<usize>,
    articles: Option<usize>,
    images:   Option<usize>,
}

#[derive(Debug, Deserialize, Default, Clone)]
#[serde(deny_unknown_fields)]
struct RawDefaults {
    outfolder:       Option<String>,
    dbpath:          Option<String>,
    limit:           Option<usize>,
    kobo:            Option<bool>,
    no_images:       Option<bool>,
    max_image_width: Option<u32>,
    force:             Option<bool>,
    content_selectors: Option<Vec<String>>,
    remove_selectors:  Option<Vec<String>>,
    feed_content:      Option<bool>,
    report_times:      Option<bool>,
    log:               Option<bool>,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
struct RawFeed {
    url:             String,
    name:            Option<String>,
    enabled:         Option<bool>,
    limit:           Option<usize>,
    kobo:            Option<bool>,
    no_images:       Option<bool>,
    max_image_width: Option<u32>,
    force:             Option<bool>,
    outfolder:         Option<String>,
    content_selectors: Option<Vec<String>>,
    remove_selectors:  Option<Vec<String>>,
    feed_content:      Option<bool>,
    report_times:      Option<bool>,
    // dbpath intentionally absent — deny_unknown_fields rejects it with a clear error
}

impl RawFeed {
    fn ad_hoc(url: String) -> Self {
        Self {
            url,
            name: None,
            enabled: Some(true),
            limit: None,
            kobo: None,
            no_images: None,
            max_image_width: None,
            force: None,
            outfolder: None,
            content_selectors: None,
            remove_selectors: None,
            feed_content: None,
            report_times: None,
        }
    }
}

#[derive(Debug, Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawConfig {
    defaults:    Option<RawDefaults>,
    concurrency: Option<RawConcurrency>,
    #[serde(default)]
    feeds: Vec<RawFeed>,
}

/// Per-feed settings after applying CLI > feed > defaults > built-in precedence.
pub struct ResolvedFeedConfig {
    pub url:               String,
    pub name:              Option<String>,
    pub limit:             Option<usize>,
    pub force:             bool,
    pub no_images:         bool,
    pub max_image_width:   u32,
    pub kobo:              bool,
    pub outfolder:         Option<String>,
    pub content_selectors: Option<Vec<String>>,
    pub remove_selectors:  Option<Vec<String>>,
    /// Build articles from the HTML embedded in the feed instead of scraping
    /// the article pages (items without embedded content are still scraped).
    pub feed_content:      bool,
    pub report_times:      bool,
}

impl ResolvedFeedConfig {
    /// Short human name: the configured `name`, else derived from the feed's domain.
    /// Used for the cover title and the end-of-run report.
    pub fn display_name(&self) -> String {
        self.name.clone().unwrap_or_else(|| crate::hostname::domain_title(&self.url))
    }
}

/// Parallelism limits for a run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Concurrency {
    pub feeds:    usize,
    pub articles: usize,
    pub images:   usize,
}

impl Concurrency {
    /// Defaults picked from available memory and CPU cores (e-readers have
    /// very little RAM), then overridden by any `[concurrency]` keys. These
    /// bound downloads in flight; the memory-heavy work (parsing, decoding) is
    /// limited separately to one job per core, so even the smallest tier can
    /// keep several slow connections busy.
    fn detect(overrides: Option<&RawConcurrency>) -> Self {
        // If memory can't be read, assume the constrained case (e-readers).
        let avail_mb = sysinfo::System::new()
            .map(|mut sys| {
                sys.refresh_memory();
                sys.available_memory() / 1024 / 1024
            })
            .unwrap_or(0);
        let cores = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1);

        let mut c = if avail_mb < 300 {
            Concurrency { feeds: 4, articles: 4, images: 2 }
        } else if avail_mb < 800 {
            Concurrency { feeds: 4, articles: 4, images: 4 }
        } else if cores >= 4 {
            Concurrency { feeds: 5, articles: 5, images: 8 }
        } else {
            Concurrency { feeds: 4, articles: 4, images: 6 }
        };
        if let Some(o) = overrides {
            if let Some(f) = o.feeds    { c.feeds    = f; }
            if let Some(a) = o.articles { c.articles = a; }
            if let Some(i) = o.images   { c.images   = i; }
        }
        c
    }
}

/// Everything a run needs, fully resolved from CLI + config file.
pub struct RunPlan {
    /// Feeds to process, in config order. Empty means "nothing to do".
    pub feeds:        Vec<ResolvedFeedConfig>,
    /// Name and URL of every enabled feed in the config file, whichever were
    /// selected for this run.
    pub known_feeds:  Vec<(String, String)>,
    /// SQLite cache shared by all feeds.
    pub db_path:      PathBuf,
    pub concurrency:  Concurrency,
    /// Mirror log lines to `feedbook.log` next to the binary.
    pub log_to_file:  bool,
    /// Print the timing report (`--report-times` or any feed's `report_times`).
    pub report_times: bool,
}

/// Loads the config file (if any) and resolves the run.
pub fn plan_run(args: &Args) -> Result<RunPlan, AppError> {
    let loaded = load_config(args.config.as_deref())?;
    let (raw, config_dir) = match &loaded {
        Some((raw, path)) => (Some(raw), path.parent().unwrap_or(Path::new(".")).to_path_buf()),
        None => (None, std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))),
    };
    let defaults = raw.and_then(|r| r.defaults.clone()).unwrap_or_default();

    let feeds: Vec<ResolvedFeedConfig> = match (raw, &args.url) {
        (None, None) => return Err(AppError::NoUrl),
        // --url selects one feed: its config entry if listed, else ad hoc.
        (_, Some(url)) => {
            let feed = raw.and_then(|r| r.feeds.iter().find(|f| &f.url == url))
                .cloned()
                .unwrap_or_else(|| RawFeed::ad_hoc(url.clone()));
            vec![merge(args, &defaults, &feed, &config_dir)]
        }
        (Some(raw), None) => raw.feeds.iter()
            .filter(|f| f.enabled.unwrap_or(true))
            .map(|f| merge(args, &defaults, f, &config_dir))
            .collect(),
    };

    let known_feeds = raw.into_iter()
        .flat_map(|r| &r.feeds)
        .filter(|f| f.enabled.unwrap_or(true))
        .map(|f| (merge(args, &defaults, f, &config_dir).display_name(), f.url.clone()))
        .collect();

    let dbpath = args.dbpath.clone()
        .or_else(|| defaults.dbpath.as_deref().map(|p| resolve_path(p, &config_dir).display().to_string()));
    let db_path = match dbpath {
        None => default_db_path()?,
        Some(p) => {
            let p = PathBuf::from(p);
            if p.is_dir() { p.join("feedbook.sql") } else { p }
        }
    };

    Ok(RunPlan {
        report_times: args.report_times.unwrap_or(false) || feeds.iter().any(|f| f.report_times),
        log_to_file:  args.log.unwrap_or(false) || defaults.log.unwrap_or(false),
        concurrency:  Concurrency::detect(raw.and_then(|r| r.concurrency.as_ref())),
        db_path,
        feeds,
        known_feeds,
    })
}

/// `<local data dir>/feedbook/feedbook.sql`.
fn default_db_path() -> Result<PathBuf, AppError> {
    let dir = dirs::data_local_dir()
        .ok_or_else(|| AppError::Other("Could not find local data directory".to_string()))?;
    Ok(dir.join("feedbook").join("feedbook.sql"))
}

fn resolve_path(raw: &str, config_dir: &Path) -> PathBuf {
    if raw.starts_with("~/") || raw.starts_with("~\\") {
        let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
        home.join(&raw[2..])
    } else {
        let p = PathBuf::from(raw);
        if p.is_absolute() { p } else { config_dir.join(p) }
    }
}

fn merge(cli: &Args, defaults: &RawDefaults, feed: &RawFeed, config_dir: &Path) -> ResolvedFeedConfig {
    let resolve = |s: &str| resolve_path(s, config_dir).display().to_string();

    ResolvedFeedConfig {
        url:             feed.url.clone(),
        name:            feed.name.clone(),
        limit:           cli.limit.or(feed.limit).or(defaults.limit),
        force:           cli.force.or(feed.force).or(defaults.force).unwrap_or(false),
        no_images:       cli.no_images.or(feed.no_images).or(defaults.no_images).unwrap_or(false),
        max_image_width: cli.max_image_width.or(feed.max_image_width).or(defaults.max_image_width).unwrap_or(460),
        kobo:            cli.kobo.or(feed.kobo).or(defaults.kobo).unwrap_or(false),
        outfolder:         cli.outfolder.as_deref().map(resolve)
                               .or_else(|| feed.outfolder.as_deref().map(resolve))
                               .or_else(|| defaults.outfolder.as_deref().map(resolve)),
        content_selectors: cli.content_selectors.clone()
                               .or_else(|| feed.content_selectors.clone())
                               .or_else(|| defaults.content_selectors.clone()),
        remove_selectors:  cli.remove_selectors.clone()
                               .or_else(|| feed.remove_selectors.clone())
                               .or_else(|| defaults.remove_selectors.clone()),
        feed_content:      cli.feed_content.or(feed.feed_content).or(defaults.feed_content).unwrap_or(false),
        report_times:      cli.report_times.or(feed.report_times).or(defaults.report_times).unwrap_or(false),
    }
}

fn load_config(cli_config_path: Option<&str>) -> Result<Option<(RawConfig, PathBuf)>, AppError> {
    let path = if let Some(p) = cli_config_path {
        let p = PathBuf::from(p);
        if !p.exists() {
            return Err(AppError::ConfigNotFound(p.display().to_string()));
        }
        p
    } else {
        match config_search_paths().into_iter().find(|p| p.exists()) {
            Some(p) => p,
            None => return Ok(None),
        }
    };

    let content = std::fs::read_to_string(&path).map_err(|e| AppError::Config {
        path: path.display().to_string(),
        msg: e.to_string(),
    })?;

    let raw: RawConfig = toml::from_str(&content).map_err(|e| AppError::ConfigParse {
        path: path.display().to_string(),
        source: e,
    })?;

    Ok(Some((raw, path)))
}

fn config_search_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();

    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        paths.push(dir.join("feedbook.toml"));
    }

    if let Ok(cwd) = std::env::current_dir() {
        paths.push(cwd.join("feedbook.toml"));
    }

    if let Some(config_dir) = dirs::config_dir() {
        paths.push(config_dir.join("feedbook").join("feedbook.toml"));
    }

    paths
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::Args;

    fn blank_args() -> Args {
        Args {
            url: None,
            config: None,
            limit: None,
            force: None,
            no_images: None,
            max_image_width: None,
            dbpath: None,
            kobo: None,
            outfolder: None,
            content_selectors: None,
            remove_selectors: None,
            feed_content: None,
            report_times: None,
            log: None,
            kobo_ui: false,
            trace: None,
        }
    }

    fn blank_defaults() -> RawDefaults {
        RawDefaults::default()
    }

    fn make_feed(url: &str) -> RawFeed {
        RawFeed::ad_hoc(url.to_string())
    }

    // ── resolve_path ──────────────────────────────────────────────────────────

    #[test]
    fn resolve_path_tilde_expands_to_home() {
        let config_dir = Path::new("/tmp");
        let result = resolve_path("~/documents/db.sql", config_dir);
        let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
        assert_eq!(result, home.join("documents/db.sql"));
    }

    #[test]
    fn resolve_path_absolute_returned_as_is() {
        let config_dir = Path::new("/tmp/config");
        let abs = if cfg!(windows) { "C:\\data\\db.sql" } else { "/data/db.sql" };
        let result = resolve_path(abs, config_dir);
        assert_eq!(result, PathBuf::from(abs));
    }

    #[test]
    fn resolve_path_relative_joined_to_config_dir() {
        let config_dir = Path::new("/tmp/config");
        let result = resolve_path("db.sql", config_dir);
        assert_eq!(result, PathBuf::from("/tmp/config/db.sql"));
    }

    // ── merge ──────────────────────────────────────────────────────────────────

    #[test]
    fn merge_cli_wins_over_feed_and_defaults() {
        let mut cli = blank_args();
        cli.limit = Some(1);
        let mut feed = make_feed("https://example.com/feed");
        feed.limit = Some(5);
        let mut defaults = blank_defaults();
        defaults.limit = Some(10);
        let cfg = merge(&cli, &defaults, &feed, Path::new("."));
        assert_eq!(cfg.limit, Some(1));
    }

    #[test]
    fn merge_feed_wins_over_defaults_when_no_cli() {
        let cli = blank_args();
        let mut feed = make_feed("https://example.com/feed");
        feed.limit = Some(5);
        let mut defaults = blank_defaults();
        defaults.limit = Some(10);
        let cfg = merge(&cli, &defaults, &feed, Path::new("."));
        assert_eq!(cfg.limit, Some(5));
    }

    #[test]
    fn merge_fallback_defaults_when_all_none() {
        let cli = blank_args();
        let defaults = blank_defaults();
        let feed = make_feed("https://example.com/feed");
        let cfg = merge(&cli, &defaults, &feed, Path::new("."));
        assert!(!cfg.force);
        assert!(!cfg.no_images);
        assert_eq!(cfg.max_image_width, 460);
        assert!(!cfg.kobo);
        assert!(!cfg.report_times);
        assert!(!cfg.feed_content);
        assert!(cfg.limit.is_none());
    }

    #[test]
    fn merge_feed_content_feed_overrides_defaults_and_cli_overrides_feed() {
        let mut defaults = blank_defaults();
        defaults.feed_content = Some(true);
        let mut feed = make_feed("https://example.com/feed");
        assert!(merge(&blank_args(), &defaults, &feed, Path::new(".")).feed_content);
        feed.feed_content = Some(false);
        assert!(!merge(&blank_args(), &defaults, &feed, Path::new(".")).feed_content);
        let mut cli = blank_args();
        cli.feed_content = Some(true);
        assert!(merge(&cli, &defaults, &feed, Path::new(".")).feed_content);
    }

    #[test]
    fn plan_run_accepts_feed_content_key() {
        let dir = tempfile::tempdir().unwrap();
        let mut args = blank_args();
        args.config = Some(write_config(dir.path(), r#"
            [defaults]
            feed_content = true
            [[feeds]]
            url = "https://a.example/feed"
            [[feeds]]
            url = "https://b.example/feed"
            feed_content = false
        "#));
        let plan = plan_run(&args).unwrap();
        let flags: Vec<bool> = plan.feeds.iter().map(|f| f.feed_content).collect();
        assert_eq!(flags, [true, false]);
    }

    #[test]
    fn merge_content_selectors_propagated_from_feed() {
        let cli = blank_args();
        let defaults = blank_defaults();
        let mut feed = make_feed("https://example.com/feed");
        feed.content_selectors = Some(vec!["div.article-body".to_string()]);
        let cfg = merge(&cli, &defaults, &feed, Path::new("."));
        assert_eq!(cfg.content_selectors, Some(vec!["div.article-body".to_string()]));
    }

    #[test]
    fn merge_kobo_flag_from_defaults() {
        let cli = blank_args();
        let mut defaults = blank_defaults();
        defaults.kobo = Some(true);
        let feed = make_feed("https://example.com/feed");
        let cfg = merge(&cli, &defaults, &feed, Path::new("."));
        assert!(cfg.kobo);
    }

    #[test]
    fn merge_feed_url_preserved() {
        let cli = blank_args();
        let defaults = blank_defaults();
        let feed = make_feed("https://example.com/rss");
        let cfg = merge(&cli, &defaults, &feed, Path::new("."));
        assert_eq!(cfg.url, "https://example.com/rss");
    }

    // ── plan_run ──────────────────────────────────────────────────────────────

    fn write_config(dir: &Path, body: &str) -> String {
        let path = dir.join("feedbook.toml");
        std::fs::write(&path, body).unwrap();
        path.display().to_string()
    }

    #[test]
    fn plan_run_selects_enabled_feeds_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let mut args = blank_args();
        args.config = Some(write_config(dir.path(), r#"
            [[feeds]]
            url = "https://a.example/feed"
            [[feeds]]
            url = "https://b.example/feed"
            enabled = false
            [[feeds]]
            url = "https://c.example/feed"
        "#));
        let plan = plan_run(&args).unwrap();
        let urls: Vec<&str> = plan.feeds.iter().map(|f| f.url.as_str()).collect();
        assert_eq!(urls, ["https://a.example/feed", "https://c.example/feed"]);
    }

    #[test]
    fn plan_run_url_picks_matching_entry_settings() {
        let dir = tempfile::tempdir().unwrap();
        let mut args = blank_args();
        args.config = Some(write_config(dir.path(), r#"
            [[feeds]]
            url = "https://a.example/feed"
            limit = 7
            [[feeds]]
            url = "https://b.example/feed"
            name = "B"
            [[feeds]]
            url = "https://c.example/feed"
            enabled = false
        "#));
        args.url = Some("https://a.example/feed".to_string());
        let plan = plan_run(&args).unwrap();
        assert_eq!(plan.feeds.len(), 1);
        assert_eq!(plan.feeds[0].limit, Some(7));
        let known: Vec<&str> = plan.known_feeds.iter().map(|(_, url)| url.as_str()).collect();
        assert_eq!(known, ["https://a.example/feed", "https://b.example/feed"]);
        assert_eq!(plan.known_feeds[1].0, "B");
    }

    #[test]
    fn plan_run_dbpath_dir_gets_filename_and_is_config_relative() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("data")).unwrap();
        let mut args = blank_args();
        args.config = Some(write_config(dir.path(), r#"
            [defaults]
            dbpath = "data"
            log = true
            [[feeds]]
            url = "https://a.example/feed"
            report_times = true
        "#));
        let plan = plan_run(&args).unwrap();
        assert_eq!(plan.db_path, dir.path().join("data").join("feedbook.sql"));
        assert!(plan.log_to_file);
        assert!(plan.report_times);
    }

    #[test]
    fn plan_run_concurrency_overrides_apply() {
        let dir = tempfile::tempdir().unwrap();
        let mut args = blank_args();
        args.config = Some(write_config(dir.path(), r#"
            [concurrency]
            feeds = 1
            images = 9
            [[feeds]]
            url = "https://a.example/feed"
        "#));
        let c = plan_run(&args).unwrap().concurrency;
        assert_eq!((c.feeds, c.images), (1, 9));
    }

    #[test]
    fn plan_run_rejects_per_feed_dbpath() {
        let dir = tempfile::tempdir().unwrap();
        let mut args = blank_args();
        args.config = Some(write_config(dir.path(), r#"
            [[feeds]]
            url = "https://a.example/feed"
            dbpath = "x.sql"
        "#));
        assert!(matches!(plan_run(&args), Err(AppError::ConfigParse { .. })));
    }

    #[test]
    fn display_name_prefers_configured_name() {
        let mut cfg = merge(&blank_args(), &blank_defaults(), &make_feed("https://www.example.com/rss"), Path::new("."));
        assert_eq!(cfg.display_name(), "example");
        cfg.name = Some("My Feed".to_string());
        assert_eq!(cfg.display_name(), "My Feed");
    }
}
