use clap::Parser;

#[derive(Parser)]
#[command(name = "feedbook", about = "Generate EPUB from RSS/Atom feed")]
pub struct Args {
    /// URL of the RSS/Atom feed (optional when a config file is present)
    #[arg(long)]
    pub url: Option<String>,

    /// Path to a feedbook.toml config file
    #[arg(long)]
    pub config: Option<String>,

    /// Maximum number of articles to include
    #[arg(long)]
    pub limit: Option<usize>,

    /// Re-fetch all articles from the web, ignoring and overwriting the cache
    #[arg(long, num_args = 0..=1, default_missing_value = "true")]
    pub force: Option<bool>,

    /// Disable image downloading and embedding
    #[arg(long, num_args = 0..=1, default_missing_value = "true")]
    pub no_images: Option<bool>,

    /// Maximum image width in pixels
    #[arg(long)]
    pub max_image_width: Option<u32>,

    /// Path to the SQLite database file or directory (default: system local-data dir)
    #[arg(long)]
    pub dbpath: Option<String>,

    /// Produce Kobo KEPUB (.kepub.epub) instead of standard EPUB
    #[arg(long, num_args = 0..=1, default_missing_value = "true")]
    pub kobo: Option<bool>,

    /// Directory where the output EPUB/KEPUB should be written (default: current dir)
    #[arg(long)]
    pub outfolder: Option<String>,

    /// CSS selectors whose matching elements form the article body (bypasses Readability)
    #[arg(long, num_args = 1..)]
    pub content_selectors: Option<Vec<String>>,

    /// CSS selectors whose matching elements are stripped before extraction
    #[arg(long, num_args = 1..)]
    pub remove_selectors: Option<Vec<String>>,

    /// Build articles from the full HTML embedded in the feed instead of scraping each page
    #[arg(long, num_args = 0..=1, default_missing_value = "true")]
    pub feed_content: Option<bool>,

    /// Print timing information for each pipeline stage
    #[arg(long, num_args = 0..=1, default_missing_value = "true")]
    pub report_times: Option<bool>,

    /// Write a timestamped log of the entire run to feedbook.log next to the binary
    #[arg(long, num_args = 0..=1, default_missing_value = "true")]
    pub log: Option<bool>,

    /// On a Kobo: show progress and results in dialogs (needs NickelDBus), add
    /// new books to the library and list the feeds in NickelMenu
    #[arg(long)]
    pub kobo_ui: bool,

    /// Write a Chrome/Perfetto trace JSON to this path (open at https://ui.perfetto.dev/)
    #[arg(long)]
    pub trace: Option<String>,
}
