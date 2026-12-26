//! Live status of every feed in a run. The update writes it, a user interface
//! (kobo_ui.rs) reads snapshots; neither knows about the other.

use std::sync::{Arc, Mutex};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Stage {
    Waiting,
    Checking,
    Articles { done: usize, total: usize },
    Building,
    /// `missed` articles could not be downloaded. `new_book`: the file did not
    /// exist before.
    Updated { new_articles: usize, missed: usize, new_book: bool },
    UpToDate,
    Failed(String),
}

impl Stage {
    pub fn is_finished(&self) -> bool {
        matches!(self, Self::Updated { .. } | Self::UpToDate | Self::Failed(_))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FeedStatus {
    pub name:  String,
    pub stage: Stage,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Snapshot {
    /// In config order.
    pub feeds: Vec<FeedStatus>,
    /// Title of the article finished last.
    pub latest_article: Option<String>,
}

/// Shared by all feeds of a run; cloning gives another handle to the same board.
#[derive(Clone)]
pub struct Board(Arc<Mutex<Snapshot>>);

impl Board {
    pub fn new(names: impl IntoIterator<Item = String>) -> Self {
        let feeds = names.into_iter().map(|name| FeedStatus { name, stage: Stage::Waiting }).collect();
        Self(Arc::new(Mutex::new(Snapshot { feeds, latest_article: None })))
    }

    /// The handle through which feed number `index` reports.
    pub fn feed(&self, index: usize) -> FeedProgress {
        FeedProgress { board: self.clone(), index }
    }

    pub fn snapshot(&self) -> Snapshot {
        self.0.lock().unwrap().clone()
    }
}

#[derive(Clone)]
pub struct FeedProgress {
    board: Board,
    index: usize,
}

impl FeedProgress {
    pub fn set(&self, stage: Stage) {
        self.board.0.lock().unwrap().feeds[self.index].stage = stage;
    }

    /// Counts one article of the current `Stage::Articles`, successful or not.
    pub fn article_done(&self, title: &str) {
        let mut state = self.board.0.lock().unwrap();
        if let Stage::Articles { done, .. } = &mut state.feeds[self.index].stage {
            *done += 1;
        }
        state.latest_article = Some(title.to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn feeds_report_independently_to_one_board() {
        let board = Board::new(["a".to_string(), "b".to_string()]);
        let (a, b) = (board.feed(0), board.feed(1));
        a.set(Stage::Articles { done: 0, total: 2 });
        a.article_done("First");
        b.set(Stage::UpToDate);

        let snapshot = board.snapshot();
        assert_eq!(snapshot.feeds[0].stage, Stage::Articles { done: 1, total: 2 });
        assert_eq!(snapshot.feeds[1].stage, Stage::UpToDate);
        assert_eq!(snapshot.latest_article.as_deref(), Some("First"));
    }
}
