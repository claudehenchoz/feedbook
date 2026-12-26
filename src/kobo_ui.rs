//! The on-device user interface (`--kobo-ui`): a native dialog that follows the
//! update feed by feed, then shows what came of it (ADR-0015).

use std::fs::File;
use std::future::Future;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use crate::nickel::{self, Answer, Dialog};
use crate::progress::{Board, FeedStatus, Snapshot, Stage};

/// Time between looks at the board. E-ink needs a moment for each picture.
const REFRESH: Duration = Duration::from_millis(1000);

/// Feeds listed in the dialog; more would not fit on the screen.
const MAX_ROWS: usize = 12;

/// Results nobody dismisses don't keep the process alive forever.
const RESULT_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// Longest wait for a network; the user may have to pick one first.
const WIFI_SECONDS: usize = 60;

const LOCK_PATH: &str = "/tmp/feedbook.lock";
/// Created by a second launch to bring a hidden dialog back.
const SHOW_PATH: &str = "/tmp/feedbook.show";

/// Held by the launch that is updating.
pub struct RunLock(#[expect(dead_code, reason = "unlocks on drop")] File);

/// `None` if another launch is updating; that one then shows its dialog again.
pub fn acquire_lock() -> std::io::Result<Option<RunLock>> {
    let file = File::create(LOCK_PATH)?;
    match file.try_lock() {
        Ok(()) => {
            let _ = std::fs::remove_file(SHOW_PATH);
            Ok(Some(RunLock(file)))
        }
        Err(std::fs::TryLockError::WouldBlock) => {
            File::create(SHOW_PATH)?;
            Ok(None)
        }
        Err(std::fs::TryLockError::Error(e)) => Err(e),
    }
}

/// How an update watched by the user ended.
pub enum Watched<T> {
    Finished { output: T, hidden: bool },
    Stopped,
}

#[derive(PartialEq, Eq)]
enum Closed {
    Stopped,
    Hidden,
    Finished,
}

/// The dialog that follows an update.
pub struct ProgressDialog<'a> {
    board:  &'a Board,
    title:  String,
    /// The body on the screen.
    shown:  String,
    /// `None` while hidden.
    dialog: Option<Dialog>,
}

impl<'a> ProgressDialog<'a> {
    /// Returns at once, so that preparing the update doesn't delay the dialog.
    pub fn open(board: &'a Board) -> Self {
        let snapshot = board.snapshot();
        let (title, shown) = (progress_title(&snapshot), progress_body(&snapshot));
        let dialog = Some(Dialog::open(&title, &shown, "Hide", Some("Stop")));
        Self { board, title, shown, dialog }
    }

    /// Runs `update` to its end, unless the user stops it, which drops it.
    pub async fn watch<T>(self, update: impl Future<Output = T>) -> Watched<T> {
        let finished = AtomicBool::new(false);
        let mut dialog = std::pin::pin!(self.follow(&finished));
        let output = tokio::select! {
            output = update => output,
            _ = &mut dialog => return Watched::Stopped,
        };
        finished.store(true, Ordering::Relaxed);
        let hidden = dialog.await == Closed::Hidden;
        Watched::Finished { output, hidden }
    }

    pub async fn close(self) {
        if let Some(dialog) = self.dialog {
            dialog.close().await;
        }
    }

    /// Keeps the dialog current until the update is finished or stopped.
    async fn follow(mut self, finished: &AtomicBool) -> Closed {
        let mut ticks = tokio::time::interval(REFRESH);
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            let answer = match &mut self.dialog {
                Some(open) => tokio::select! {
                    answer = open.answer() => Some(answer),
                    _ = ticks.tick() => None,
                },
                None => {
                    ticks.tick().await;
                    None
                }
            };
            match answer {
                Some(Answer::Act) => return Closed::Stopped,
                // Nickel also dismisses dialogs when the device goes to sleep.
                Some(Answer::Dismiss | Answer::Gone) => self.dialog = None,
                None => {}
            }
            if finished.load(Ordering::Relaxed) {
                let closed = if self.dialog.is_some() { Closed::Finished } else { Closed::Hidden };
                self.close().await;
                return closed;
            }
            let body = progress_body(&self.board.snapshot());
            if std::fs::remove_file(SHOW_PATH).is_ok() && self.dialog.is_none() {
                self.dialog = Some(Dialog::open(&self.title, &body, "Hide", Some("Stop")));
                self.shown = body;
            } else if let Some(open) = &self.dialog && body != self.shown {
                open.set_body(&body).await;
                self.shown = body;
            }
        }
    }
}

/// Shows the outcome; true if the user wants the failed feeds tried again.
pub async fn show_result(result: &Snapshot) -> bool {
    let failed = count(result, |s| matches!(s, Stage::Failed(_))) > 0;
    let mut dialog = Dialog::open(&result_title(result), &result_body(result), "Done", failed.then_some("Try again"));
    let answer = tokio::time::timeout(RESULT_TIMEOUT, dialog.answer()).await;
    match answer {
        Ok(answer) => answer == Answer::Act,
        Err(_) => {
            dialog.close().await;
            false
        }
    }
}

/// The outcome in a line, for a user who hid the dialog and may be reading.
pub async fn toast_result(result: &Snapshot) {
    nickel::toast(&summary(result)).await;
}

pub async fn show_error(message: &str) {
    // Leaves out the TOML parser's underlining, which needs a fixed-width font.
    let lines: Vec<String> = message.lines().filter(|l| !l.trim_start().starts_with('|')).map(escape).collect();
    let body = lines.join("<br>");
    let mut dialog = Dialog::open("Feedbook could not start", &body, "Close", None);
    let _ = tokio::time::timeout(RESULT_TIMEOUT, dialog.answer()).await;
}

/// Makes sure there is a network, asking Nickel to connect if need be; false
/// if that failed or the user cancelled it.
pub async fn ensure_online() -> bool {
    let online = || has_default_route(Path::new("/proc/net/route"));
    if online() {
        return true;
    }
    let mut connecting = std::pin::pin!(nickel::connect_wifi());
    let mut answered = false;
    // Nickel says nothing when the user closes its list of networks, and
    // "connected" comes a little before there is an address and a route.
    for _ in 0..WIFI_SECONDS {
        tokio::select! {
            connected = &mut connecting, if !answered => {
                answered = true;
                if !connected {
                    break;
                }
            }
            _ = tokio::time::sleep(Duration::from_secs(1)) => {}
        }
        if online() {
            return true;
        }
    }
    nickel::toast("Feedbook needs a Wi-Fi connection").await;
    false
}

/// If the routing table can't be read, assumes a network.
fn has_default_route(table: &Path) -> bool {
    std::fs::read_to_string(table).map_or(true, |t| routes_to_internet(&t))
}

fn routes_to_internet(table: &str) -> bool {
    table.lines().skip(1).any(|line| line.split_whitespace().nth(1) == Some("00000000"))
}

// ── Texts ────────────────────────────────────────────────────────────────────
// The dialog leaves traces of its old frame when its height changes, so the
// number of lines stays the same for the whole update.

fn count(snapshot: &Snapshot, what: impl Fn(&Stage) -> bool) -> usize {
    snapshot.feeds.iter().filter(|f| what(&f.stage)).count()
}

fn plural(n: usize, noun: &str) -> String {
    format!("{n} {noun}{}", if n == 1 { "" } else { "s" })
}

fn progress_title(snapshot: &Snapshot) -> String {
    match snapshot.feeds.as_slice() {
        [feed] => format!("Updating {}", shorten(&feed.name, 28)),
        feeds => format!("Updating {} feeds", feeds.len()),
    }
}

fn progress_body(snapshot: &Snapshot) -> String {
    let done = count(snapshot, Stage::is_finished);
    let latest = snapshot.latest_article.as_deref().map_or("&nbsp;".to_string(), |t| escape(&shorten(t, 44)));
    format!(
        "{}{}<p><font color=\"#555555\">{} of {} done<br>{latest}</font></p>",
        feed_table(&snapshot.feeds),
        bar(percent(&snapshot.feeds)),
        done,
        plural(snapshot.feeds.len(), "feed"),
    )
}

fn result_title(result: &Snapshot) -> String {
    let failed = count(result, |s| matches!(s, Stage::Failed(_)));
    let updated = count(result, |s| matches!(s, Stage::Updated { .. }));
    if failed == result.feeds.len() {
        "Update failed"
    } else if failed > 0 {
        "Some feeds failed"
    } else if updated > 0 && result.feeds.len() == 1 {
        "Feed updated"
    } else if updated > 0 {
        "Feeds updated"
    } else {
        "Nothing new"
    }
    .to_string()
}

fn result_body(result: &Snapshot) -> String {
    format!("{}<p>{}</p>", feed_table(&result.feeds), summary(result))
}

fn summary(result: &Snapshot) -> String {
    let news: Vec<usize> = result.feeds.iter().filter_map(|f| match f.stage {
        Stage::Updated { new_articles, .. } if new_articles > 0 => Some(new_articles),
        _ => None,
    }).collect();
    let rebuilt = count(result, |s| matches!(s, Stage::Updated { new_articles: 0, .. }));
    let failed = count(result, |s| matches!(s, Stage::Failed(_)));

    let mut parts = Vec::new();
    if !news.is_empty() {
        parts.push(format!("{} in {}.", plural(news.iter().sum(), "new article"), plural(news.len(), "feed")));
    } else if rebuilt > 0 {
        parts.push(format!("{} rebuilt, no new articles.", plural(rebuilt, "book")));
    }
    if failed > 0 {
        parts.push(format!("{} could not be updated.", plural(failed, "feed")));
    }
    if parts.is_empty() {
        parts.push("No new articles.".to_string());
    }
    parts.join(" ")
}

fn feed_table(feeds: &[FeedStatus]) -> String {
    let rows = visible_rows(feeds);
    let mut html = String::from("<table width=\"100%\" cellpadding=\"5\">");
    for feed in &rows {
        let name = escape(&shorten(&feed.name, 26));
        let status = escape(&shorten(&stage_text(&feed.stage), 22)).replace(' ', "&nbsp;");
        let (name, status) = match feed.stage {
            Stage::Waiting => (grey(&name), grey(&status)),
            Stage::UpToDate => (name, grey(&status)),
            Stage::Checking | Stage::Articles { .. } | Stage::Building => (format!("<b>{name}</b>"), status),
            Stage::Updated { .. } | Stage::Failed(_) => (name, format!("<b>{status}</b>")),
        };
        html += &format!("<tr><td>{name}</td><td align=\"right\">{status}</td></tr>");
    }
    if rows.len() < feeds.len() {
        html += &format!("<tr><td colspan=\"2\">{}</td></tr>", grey(&format!("and {} more", feeds.len() - rows.len())));
    }
    html + "</table>"
}

/// Up to `MAX_ROWS` feeds in config order, the most interesting ones first to
/// get a place.
fn visible_rows(feeds: &[FeedStatus]) -> Vec<&FeedStatus> {
    let interest = |stage: &Stage| match stage {
        Stage::Checking | Stage::Articles { .. } | Stage::Building => 0,
        Stage::Failed(_) => 1,
        Stage::Updated { .. } => 2,
        Stage::Waiting => 3,
        Stage::UpToDate => 4,
    };
    let mut order: Vec<usize> = (0..feeds.len()).collect();
    order.sort_by_key(|&i| interest(&feeds[i].stage));
    order.truncate(MAX_ROWS);
    order.sort_unstable();
    order.into_iter().map(|i| &feeds[i]).collect()
}

fn stage_text(stage: &Stage) -> String {
    match stage {
        Stage::Waiting => "Waiting".to_string(),
        Stage::Checking => "Checking…".to_string(),
        Stage::Articles { done, total } => format!("{done} of {}", plural(*total, "article")),
        Stage::Building => "Making book…".to_string(),
        Stage::Updated { new_articles, missed, .. } if *missed > 0 => format!("✓ {new_articles} new, {missed} failed"),
        Stage::Updated { new_articles: 0, .. } => "✓ Rebuilt".to_string(),
        Stage::Updated { new_articles, .. } => format!("✓ {new_articles} new"),
        Stage::UpToDate => "Up to date".to_string(),
        Stage::Failed(reason) => reason.clone(),
    }
}

/// Overall progress. Articles take most of a feed's time.
fn percent(feeds: &[FeedStatus]) -> usize {
    let total: usize = feeds.iter().map(|f| match f.stage {
        Stage::Waiting => 0,
        Stage::Checking => 5,
        Stage::Articles { done, total } => 10 + 80 * done.min(total) / total.max(1),
        Stage::Building => 90,
        Stage::Updated { .. } | Stage::UpToDate | Stage::Failed(_) => 100,
    }).sum();
    total / feeds.len().max(1)
}

/// A progress bar of table cells: Nickel's own leaves stray pixels.
fn bar(percent: usize) -> String {
    let cell = |width: usize, colour: &str| match width {
        0 => String::new(),
        _ => format!("<td width=\"{width}%\" bgcolor=\"{colour}\"><font size=\"1\">&nbsp;</font></td>"),
    };
    format!(
        "<table width=\"100%\" style=\"margin-top:14px\" cellspacing=\"0\" cellpadding=\"0\"><tr>{}{}</tr></table>",
        cell(percent, "#000000"),
        cell(100 - percent, "#cccccc"),
    )
}

fn grey(html: &str) -> String {
    format!("<font color=\"#777777\">{html}</font>")
}

fn shorten(text: &str, max_chars: usize) -> String {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.chars().count() <= max_chars {
        return text;
    }
    let cut: String = text.chars().take(max_chars - 1).collect();
    format!("{}…", cut.trim_end())
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(stages: Vec<Stage>) -> Snapshot {
        let feeds = stages.into_iter().enumerate()
            .map(|(i, stage)| FeedStatus { name: format!("Feed {i}"), stage })
            .collect();
        Snapshot { feeds, latest_article: None }
    }

    #[test]
    fn body_escapes_names_and_titles() {
        let mut s = snapshot(vec![Stage::Waiting]);
        s.feeds[0].name = "<b>Tom & Jerry".to_string();
        s.latest_article = Some("a < b".to_string());
        let body = progress_body(&s);
        assert!(body.contains("&lt;b&gt;Tom &amp; Jerry"), "{body}");
        assert!(body.contains("a &lt; b"), "{body}");
    }

    /// The height of the dialog must not change during an update.
    #[test]
    fn progress_body_keeps_its_number_of_lines() {
        let lines = |s: &Snapshot| {
            let body = progress_body(s);
            (body.matches("<tr>").count(), body.matches("<br>").count())
        };
        let mut s = snapshot(vec![Stage::Waiting; 20]);
        let before = lines(&s);
        s.feeds[3].stage = Stage::Articles { done: 1, total: 2 };
        s.feeds[4].stage = Stage::Failed("No connection".to_string());
        s.latest_article = Some("A very long headline that goes on and on and on and on and on".to_string());
        assert_eq!(lines(&s), before);
    }

    #[test]
    fn long_lists_keep_active_and_failed_feeds_visible() {
        let mut s = snapshot(vec![Stage::UpToDate; 20]);
        s.feeds[17].stage = Stage::Failed("Timed out".to_string());
        s.feeds[19].stage = Stage::Checking;
        let rows = visible_rows(&s.feeds);
        assert_eq!(rows.len(), MAX_ROWS);
        assert_eq!(rows.last().unwrap().name, "Feed 19");
        assert_eq!(rows[MAX_ROWS - 2].name, "Feed 17");
        assert!(feed_table(&s.feeds).contains("and 8 more"));
    }

    #[test]
    fn percent_runs_from_0_to_100() {
        assert_eq!(percent(&snapshot(vec![Stage::Waiting; 3]).feeds), 0);
        assert_eq!(percent(&snapshot(vec![Stage::Articles { done: 1, total: 2 }]).feeds), 50);
        assert_eq!(percent(&snapshot(vec![Stage::UpToDate, Stage::Failed(String::new())]).feeds), 100);
    }

    #[test]
    fn results_are_summed_up() {
        let updated = snapshot(vec![Stage::Updated { new_articles: 1, missed: 0, new_book: false }, Stage::UpToDate]);
        assert_eq!((result_title(&updated).as_str(), summary(&updated).as_str()), ("Feeds updated", "1 new article in 1 feed."));
        let mixed = snapshot(vec![Stage::Updated { new_articles: 3, missed: 0, new_book: false }, Stage::Failed(String::new())]);
        assert_eq!(result_title(&mixed), "Some feeds failed");
        assert_eq!(summary(&mixed), "3 new articles in 1 feed. 1 feed could not be updated.");
        let rebuilt = snapshot(vec![Stage::Updated { new_articles: 0, missed: 0, new_book: false }]);
        assert_eq!((result_title(&rebuilt).as_str(), summary(&rebuilt).as_str()), ("Feed updated", "1 book rebuilt, no new articles."));
        let failed = snapshot(vec![Stage::Failed(String::new())]);
        assert_eq!((result_title(&failed).as_str(), summary(&failed).as_str()), ("Update failed", "1 feed could not be updated."));
        let idle = snapshot(vec![Stage::UpToDate; 2]);
        assert_eq!(result_title(&idle), "Nothing new");
    }

    #[test]
    fn missed_articles_are_mentioned() {
        assert_eq!(stage_text(&Stage::Updated { new_articles: 17, missed: 3, new_book: false }), "✓ 17 new, 3 failed");
        assert_eq!(stage_text(&Stage::Updated { new_articles: 17, missed: 0, new_book: false }), "✓ 17 new");
    }

    #[test]
    fn shorten_counts_characters() {
        assert_eq!(shorten("Zürich", 6), "Zürich");
        assert_eq!(shorten("Zürich am See", 8), "Zürich…");
    }

    #[test]
    fn default_route_is_recognised() {
        let header = "Iface\tDestination\tGateway\n";
        assert!(!routes_to_internet(header));
        assert!(!routes_to_internet(&format!("{header}eth0\t0002000A\t00000000\n")));
        assert!(routes_to_internet(&format!("{header}eth0\t00000000\t0202000A\n")));
    }
}
