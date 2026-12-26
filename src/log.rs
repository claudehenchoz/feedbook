//! User-facing run log: one line per event on stdout/stderr, optionally
//! mirrored with timestamps to `feedbook.log` next to the binary.
//! (Profiling/tracing is separate — see profile.rs.)

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

pub type LogFile = Arc<Mutex<BufWriter<File>>>;

/// Creates (truncating) `feedbook.log` in the binary's directory.
/// On failure, warns on stderr and returns `None` so the run continues.
pub fn open_log_file() -> Option<LogFile> {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."));
    let path = exe_dir.join("feedbook.log");
    match std::fs::OpenOptions::new().write(true).create(true).truncate(true).open(&path) {
        Ok(f) => Some(Arc::new(Mutex::new(BufWriter::new(f)))),
        Err(e) => {
            eprintln!("Warning: could not open log file {}: {e}", path.display());
            None
        }
    }
}

/// A line-oriented log destination with an optional `prefix: ` (the feed's host).
#[derive(Clone)]
pub struct LogSink {
    prefix: String,
    file: Option<LogFile>,
}

impl LogSink {
    pub fn new(prefix: impl Into<String>, file: Option<LogFile>) -> Self {
        Self { prefix: prefix.into(), file }
    }

    /// Progress/info line on stdout (and the log file).
    pub fn println(&self, msg: &str) {
        let line = self.format(msg);
        println!("{line}");
        self.mirror(&line);
    }

    /// Error line on stderr (and the log file).
    pub fn eprintln(&self, msg: &str) {
        let line = self.format(msg);
        eprintln!("{line}");
        self.mirror(&line);
    }

    fn format(&self, msg: &str) -> String {
        if self.prefix.is_empty() {
            msg.to_string()
        } else {
            format!("{}: {}", self.prefix, msg)
        }
    }

    fn mirror(&self, line: &str) {
        if let Some(f) = &self.file
            && let Ok(mut f) = f.lock()
        {
            let ts = chrono::Local::now().format("%Y-%m-%d %H:%M:%S");
            let _ = writeln!(f, "[{ts}] {line}");
            // The last lines before a crash or a flat battery matter most.
            let _ = f.flush();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mirrors_prefixed_lines_with_timestamp() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.log");
        let file: LogFile = Arc::new(Mutex::new(BufWriter::new(File::create(&path).unwrap())));
        let sink = LogSink::new("example.com", Some(file.clone()));
        sink.println("Feed: Example");
        sink.eprintln("Error: boom");
        file.lock().unwrap().flush().unwrap();

        let text = std::fs::read_to_string(path).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].starts_with('[') && lines[0].ends_with("] example.com: Feed: Example"), "{}", lines[0]);
        assert!(lines[1].ends_with("] example.com: Error: boom"), "{}", lines[1]);
    }

    #[test]
    fn empty_prefix_has_no_separator() {
        assert_eq!(LogSink::new("", None).format("hello"), "hello");
        assert_eq!(LogSink::new("h", None).format("hello"), "h: hello");
    }
}
