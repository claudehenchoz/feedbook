use thiserror::Error;

#[derive(Debug, Error)]
pub enum AppError {
    #[error("HTTP error: {0}")]
    Http(#[from] wreq::Error),

    #[error("Feed parse error: {0}")]
    Feed(String),

    #[error("HTTP status {0}")]
    Status(u16),

    #[error("Database error: {0}")]
    Db(#[from] rusqlite::Error),

    #[error("EPUB error: {0}")]
    Epub(String),

    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),

    #[error("Config file not found: {0}")]
    ConfigNotFound(String),

    #[error("Config error in {path}: {msg}")]
    Config { path: String, msg: String },

    #[error("Config parse error in {path}: {source}")]
    ConfigParse { path: String, #[source] source: toml::de::Error },

    #[error("No feed URL provided and no config file found")]
    NoUrl,

    #[error("{0}")]
    Other(String),
}

impl AppError {
    /// A few words for a place with little room, such as a row in a dialog.
    pub fn brief(&self) -> String {
        match self {
            Self::Http(e) if e.is_timeout() => "Timed out".to_string(),
            Self::Http(e) if e.is_dns() || e.is_connect() => "No connection".to_string(),
            Self::Http(_) => "Download failed".to_string(),
            Self::Status(code) => format!("HTTP error {code}"),
            Self::Feed(_) => "Not a feed".to_string(),
            Self::Io(_) => "Could not save".to_string(),
            _ => "Failed".to_string(),
        }
    }
}
