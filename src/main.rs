mod cache;
mod cli;
mod config;
mod cover;
mod epub;
mod error;
mod favicon;
mod feed;
mod hostname;
mod http;
mod images;
mod kobo;
mod kobo_ui;
mod log;
mod model;
mod nickel;
mod pipeline;
mod policy;
mod profile;
mod progress;
mod run;
mod sanitize;
mod scraper;

use clap::Parser;
use cli::Args;
use std::path::PathBuf;
use config::{Concurrency, ResolvedFeedConfig, RunPlan};
use error::AppError;
use futures::StreamExt;
use kobo_ui::Watched;
use log::LogSink;
use progress::{Board, FeedProgress, Stage};
use run::FeedOutcome;

fn print_run_report(outcomes: &[(String, Result<FeedOutcome, ()>)], log: &LogSink) {
    let mut updated: Vec<(&str, usize)> = vec![];
    let mut skipped: Vec<&str>          = vec![];
    let mut errors:  Vec<&str>          = vec![];

    for (name, outcome) in outcomes {
        match outcome {
            Ok(FeedOutcome::Updated { new_articles, .. }) => updated.push((name, *new_articles)),
            Ok(FeedOutcome::Skipped { .. })               => skipped.push(name),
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
    log.println(&if parts.is_empty() { "Nothing to do.".to_string() } else { parts.join(" · ") });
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

    if args.kobo_ui {
        run_on_kobo(&args, &profile_handle).await
    } else {
        run_on_console(&args, &profile_handle).await
    }
}

async fn run_on_console(args: &Args, profile: &profile::ProfileHandle) -> Result<(), AppError> {
    let plan = config::plan_run(args)?;
    let session = Session::prepare(args, &plan)?;
    if plan.feeds.is_empty() {
        session.log.println("No feeds to process.");
        return Ok(());
    }
    let feeds: Vec<&ResolvedFeedConfig> = plan.feeds.iter().collect();
    let outcomes = session.update(&feeds, &new_board(&feeds)).await;
    session.report(&outcomes, profile);
    Ok(())
}

/// Like the console run, with Nickel dialogs around it. Errors were shown to
/// the user when this returns them.
async fn run_on_kobo(args: &Args, profile: &profile::ProfileHandle) -> Result<(), AppError> {
    let Some(mut lock) = kobo_ui::acquire_lock()? else {
        println!("Already running.");
        return Ok(());
    };
    let plan = match config::plan_run(args) {
        Ok(plan) => plan,
        Err(e) => {
            kobo_ui::show_error(&e.to_string()).await;
            return Err(e);
        }
    };
    if plan.feeds.is_empty() {
        kobo_ui::show_error("There are no feeds in feedbook.toml.").await;
        return Ok(());
    }

    let mut feeds: Vec<&ResolvedFeedConfig> = plan.feeds.iter().collect();
    let mut prepared: Option<Session> = None;
    while kobo_ui::ensure_online().await {
        let board = new_board(&feeds);
        let dialog = kobo_ui::ProgressDialog::open(&board);
        let session = match prepared.take().map_or_else(|| Session::prepare(args, &plan), Ok) {
            Ok(session) => prepared.insert(session),
            Err(e) => {
                dialog.close().await;
                kobo_ui::show_error(&e.to_string()).await;
                return Err(e);
            }
        };
        if let Some(launcher) = std::env::current_exe().ok().map(|exe| exe.with_file_name("run.sh"))
            && let Err(e) = kobo::write_feed_menu(&launcher, &plan.known_feeds)
        {
            session.log.eprintln(&format!("Warning: could not update NickelMenu: {e}"));
        }
        let watched = dialog.watch(session.update(&feeds, &board)).await;
        let result = board.snapshot();
        let updated = result.feeds.iter().any(|f| matches!(f.stage, Stage::Updated { .. }));
        let new_books = result.feeds.iter().any(|f| matches!(f.stage, Stage::Updated { new_book: true, .. }));
        let rescan_fully = new_books && !nickel::is_reading().await;
        if rescan_fully {
            nickel::rescan_library_fully().await;
        }
        let rescan = async {
            if updated && !rescan_fully {
                nickel::rescan_library().await;
            }
        };
        let hidden = match watched {
            Watched::Finished { output, hidden } => {
                session.report(&output, profile);
                hidden
            }
            Watched::Stopped => {
                session.log.println("Stopped.");
                tokio::join!(nickel::toast("Feedbook stopped"), rescan);
                break;
            }
        };
        // From here on a new launch may start its own update.
        drop(lock);
        if hidden {
            rescan.await;
            kobo_ui::toast_result(&result).await;
            break;
        }
        let (_, try_again) = tokio::join!(rescan, kobo_ui::show_result(&result));
        if !try_again {
            break;
        }
        let Some(again) = kobo_ui::acquire_lock()? else { break };
        lock = again;
        feeds = feeds.into_iter().zip(&result.feeds)
            .filter(|(_, status)| matches!(status.stage, Stage::Failed(_)))
            .map(|(feed, _)| feed)
            .collect();
    }
    Ok(())
}

fn new_board(feeds: &[&ResolvedFeedConfig]) -> Board {
    Board::new(feeds.iter().map(|f| f.display_name()))
}

type Outcomes = Vec<(String, Result<FeedOutcome, ()>)>;

/// What all updates of one launch share.
struct Session {
    db_path:      PathBuf,
    concurrency:  Concurrency,
    client:       wreq::Client,
    log_file:     Option<log::LogFile>,
    log:          LogSink,
    /// Article extraction and image decoding are CPU-bound and memory-hungry:
    /// one such job per core, run-wide, however many downloads are in flight.
    cpu_sem:      tokio::sync::Semaphore,
    report_times: bool,
}

impl Session {
    fn prepare(args: &Args, plan: &RunPlan) -> Result<Self, AppError> {
        let log_file = if plan.log_to_file { log::open_log_file() } else { None };
        let client = http::Http::build_client()?;
        if !plan.feeds.is_empty() {
            cache::prune_expired(&cache::open_db(&plan.db_path)?)?;
        }
        let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
        Ok(Self {
            client,
            log: LogSink::new("", log_file.clone()),
            log_file,
            cpu_sem: tokio::sync::Semaphore::new(cores),
            report_times: plan.report_times || args.trace.is_some(),
            db_path: plan.db_path.clone(),
            concurrency: plan.concurrency,
        })
    }

    /// Updates `feeds`; feed number n reports to place n on the board.
    async fn update(&self, feeds: &[&ResolvedFeedConfig], board: &Board) -> Outcomes {
        futures::stream::iter(feeds.iter().enumerate())
            .map(|(i, cfg)| self.update_feed(cfg, board.feed(i)))
            .buffer_unordered(self.concurrency.feeds)
            .collect()
            .await
    }

    async fn update_feed(&self, cfg: &ResolvedFeedConfig, progress: FeedProgress) -> (String, Result<FeedOutcome, ()>) {
        let log = LogSink::new(hostname::log_prefix(&cfg.url), self.log_file.clone());
        let result = run::run_feed(
            cfg, &self.db_path, &self.client, log.clone(), &progress, self.concurrency, &self.cpu_sem,
        ).await;
        let outcome = match result {
            Ok(outcome) => {
                progress.set(match outcome {
                    FeedOutcome::Updated { new_articles, missed, new_book } => Stage::Updated { new_articles, missed, new_book },
                    FeedOutcome::Skipped { missed: 0 } => Stage::UpToDate,
                    FeedOutcome::Skipped { .. } => Stage::Failed("Articles failed".to_string()),
                });
                Ok(outcome)
            }
            Err(e) => {
                log.eprintln(&format!("Error: {e}"));
                progress.set(Stage::Failed(e.brief()));
                Err(())
            }
        };
        (cfg.display_name(), outcome)
    }

    fn report(&self, outcomes: &Outcomes, profile: &profile::ProfileHandle) {
        print_run_report(outcomes, &self.log);
        if self.report_times {
            profile.print_summary();
        }
    }
}
