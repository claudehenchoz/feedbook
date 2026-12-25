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
mod log;
mod model;
mod pipeline;
mod policy;
mod profile;
mod run;
mod sanitize;
mod scraper;

use clap::Parser;
use cli::Args;
use error::AppError;
use futures::StreamExt;
use log::LogSink;
use run::FeedOutcome;

fn print_run_report(outcomes: &[(String, Result<FeedOutcome, ()>)], log: &LogSink) {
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

    let plan = config::plan_run(&args)?;

    let log_file = if plan.log_to_file { log::open_log_file() } else { None };
    let run_log = LogSink::new("", log_file.clone());

    if plan.feeds.is_empty() {
        run_log.println("No feeds to process.");
        return Ok(());
    }

    let concurrency = plan.concurrency;
    let client = http::Http::build_client()?;

    cache::prune_expired(&cache::open_db(&plan.db_path)?)?;

    // Article extraction and image decoding are CPU-bound and memory-hungry:
    // one such job per core, run-wide, however many downloads are in flight.
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
    let cpu_sem = tokio::sync::Semaphore::new(cores);
    let cpu_sem = &cpu_sem;

    let db_path = plan.db_path.as_path();
    let outcomes: Vec<(String, Result<FeedOutcome, ()>)> = futures::stream::iter(plan.feeds)
        .map(|cfg| {
            let client = client.clone();
            let log_file = log_file.clone();
            async move {
                let name = cfg.display_name();
                let feed_log = LogSink::new(hostname::log_prefix(&cfg.url), log_file);
                let outcome = match run::run_feed(&cfg, db_path, &client, feed_log.clone(), concurrency, cpu_sem).await {
                    Ok(o) => Ok(o),
                    Err(e) => {
                        feed_log.eprintln(&format!("Error: {e}"));
                        Err(())
                    }
                };
                (name, outcome)
            }
        })
        .buffer_unordered(concurrency.feeds)
        .collect::<Vec<_>>()
        .await;

    print_run_report(&outcomes, &run_log);

    if plan.report_times || args.trace.is_some() {
        profile_handle.print_summary();
    }

    Ok(())
}
