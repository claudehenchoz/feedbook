//! Talks to Nickel, the Kobo's own user interface, through NickelDBus' `qndb`
//! command: toasts, dialogs, Wi-Fi and library rescans. Failing calls are not
//! errors; the update matters more than the messages about it. Only the covers
//! Nickel holds in memory are dropped with a signal instead (ADR-0014).

use std::process::Stdio;
use std::time::Duration;
use tokio::io::AsyncReadExt as _;
use tokio::process::{Child, Command};

/// Longest wait for Nickel to join a network (it may ask for one first).
const WIFI_TIMEOUT: Duration = Duration::from_secs(60);
const RESCAN_TIMEOUT: Duration = Duration::from_secs(60);

fn qndb() -> Command {
    let mut command = Command::new("qndb");
    command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    command
}

async fn call(method: &str, args: &[&str]) {
    let _ = qndb().arg("-m").arg(method).args(args).status().await;
}

/// Calls `method` and waits until Nickel emits one of `signals`; returns what
/// `qndb` printed (the signal's name and value), empty after a timeout.
async fn call_and_wait(method: &str, signals: &[&str], timeout: Duration) -> String {
    let mut command = qndb();
    command.arg("-t").arg(timeout.as_millis().to_string());
    for signal in signals {
        command.args(["-s", signal]);
    }
    let output = command.args(["-m", method]).stdout(Stdio::piped()).output().await;
    output.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default()
}

pub async fn toast(text: &str) {
    call("mwcToast", &["3000", text]).await;
}

/// Lets Nickel find new and changed books. This leaves an open book and our
/// dialog on the screen, but the home screen keeps its old covers and number of
/// books.
pub async fn rescan_library() {
    call_and_wait("pfmRescanBooks", &["pfmDoneProcessing"], RESCAN_TIMEOUT).await;
}

/// Also refreshes the home screen, by simulating a USB session, which closes
/// dialogs and an open book. The home screen counts the books that were known
/// before that session, so they are imported first.
pub async fn rescan_library_fully() {
    rescan_library().await;
    call_and_wait("pfmRescanBooksFull", &["pfmDoneProcessing"], RESCAN_TIMEOUT).await;
}

/// Makes Nickel drop the cover pictures it holds in memory, which would
/// otherwise outlive their files. SIGHUP is the firmware's own "low memory"
/// signal, which empties that cache. Returns whether it was sent.
#[cfg(target_os = "linux")]
pub async fn drop_cached_covers() -> bool {
    // Nickel's signal handler allocates memory, so don't interrupt it at work.
    for _ in 0..50 {
        match find_nickel() {
            None => return false,
            Some((pid, NickelState::Idle)) => {
                // SAFETY: kill only takes integers.
                let sent = unsafe { libc::kill(pid, libc::SIGHUP) } == 0;
                // It takes 50 ms until the cache is empty.
                tokio::time::sleep(Duration::from_millis(100)).await;
                return sent;
            }
            Some((_, NickelState::Busy)) => tokio::time::sleep(Duration::from_millis(100)).await,
        }
    }
    false
}

#[cfg(not(target_os = "linux"))]
pub async fn drop_cached_covers() -> bool {
    false
}

#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NickelState {
    Idle,
    Busy,
}

/// `None` also if this Nickel doesn't handle SIGHUP, which would then end it.
#[cfg(target_os = "linux")]
fn find_nickel() -> Option<(libc::pid_t, NickelState)> {
    std::fs::read_dir("/proc").ok()?.flatten().find_map(|entry| {
        let pid = entry.file_name().to_str()?.parse().ok()?;
        let status = std::fs::read_to_string(entry.path().join("status")).ok()?;
        Some((pid, parse_status(&status)?))
    })
}

/// Reads a `/proc/<pid>/status`, whose state is that of the main thread.
#[cfg(target_os = "linux")]
fn parse_status(status: &str) -> Option<NickelState> {
    let field = |name: &str| {
        status.lines().find_map(|l| l.strip_prefix(name)?.strip_prefix(':')).map(str::trim)
    };
    if field("Name")? != "nickel" {
        return None;
    }
    let caught = u64::from_str_radix(field("SigCgt")?, 16).ok()?;
    if caught & (1 << (libc::SIGHUP - 1)) == 0 {
        return None;
    }
    Some(if field("State")?.starts_with('S') { NickelState::Idle } else { NickelState::Busy })
}

/// Whether a book is open, perhaps below a dialog.
pub async fn is_reading() -> bool {
    let output = qndb().args(["-m", "ndbCurrentView"]).stdout(Stdio::piped()).output().await;
    output.is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("ReadingView"))
}

/// Asks Nickel to connect, with its own dialogs; false if it reports a failure.
pub async fn connect_wifi() -> bool {
    let signals = ["wmNetworkConnected", "wmNetworkFailedToConnect"];
    let heard = call_and_wait("wfmConnectWireless", &signals, WIFI_TIMEOUT).await;
    !heard.contains("wmNetworkFailedToConnect")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    /// The left button, or the cross in the corner.
    Dismiss,
    /// The right button.
    Act,
    /// The dialog is gone without an answer, or never came up.
    Gone,
}

/// The one dialog NickelDBus can show. Texts may be Qt rich text.
pub struct Dialog {
    /// A `qndb` that waits for a button.
    listener: Option<Child>,
    /// What the listener printed so far.
    heard: String,
}

impl Dialog {
    /// The cross answers like the `dismiss` button, so that one must be harmless.
    pub fn open(title: &str, body: &str, dismiss: &str, act: Option<&str>) -> Self {
        let mut command = qndb();
        command.args(["-s", "dlgConfirmResult", "-m"]);
        match act {
            Some(act) => command.args(["dlgConfirmAcceptReject", title, body, act, dismiss]),
            None => command.args(["dlgConfirmReject", title, body, dismiss]),
        };
        let listener = command.stdout(Stdio::piped()).kill_on_drop(true).spawn().ok();
        Self { listener, heard: String::new() }
    }

    pub async fn set_body(&self, body: &str) {
        call("dlgConfirmSetBody", &[body]).await;
    }

    /// Waits for a button. Cancel safe: the answer stays readable.
    pub async fn answer(&mut self) -> Answer {
        let Some(stdout) = self.listener.as_mut().and_then(|l| l.stdout.as_mut()) else {
            return Answer::Gone;
        };
        let mut buffer = [0; 64];
        loop {
            match stdout.read(&mut buffer).await {
                Ok(n) if n > 0 => self.heard.push_str(&String::from_utf8_lossy(&buffer[..n])),
                _ => return Answer::Gone,
            }
            if let Some(answer) = parse_answer(&self.heard) {
                return answer;
            }
        }
    }

    pub async fn close(self) {
        call("dlgConfirmClose", &[]).await;
    }
}

/// Reads `dlgConfirmResult 1`, once its line is complete.
fn parse_answer(output: &str) -> Option<Answer> {
    let value = output.split_once("dlgConfirmResult")?.1.split_once('\n')?.0.trim();
    Some(if value == "1" { Answer::Act } else { Answer::Dismiss })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_as_printed_by_qndb() {
        assert_eq!(parse_answer("dlgConfirmResult 1\n"), Some(Answer::Act));
        assert_eq!(parse_answer("dlgConfirmResult 0\n"), Some(Answer::Dismiss));
        assert_eq!(parse_answer("dlgConfirmResult"), None);
        assert_eq!(parse_answer(""), None);
    }

    /// Values from a Libra H2O with firmware 4.38.
    #[cfg(target_os = "linux")]
    #[test]
    fn only_a_nickel_that_handles_the_signal_gets_it() {
        let status = |name: &str, state: &str, caught: &str| {
            parse_status(&format!("Name:\t{name}\nState:\t{state}\nSigCgt:\t{caught}\n"))
        };
        assert_eq!(status("nickel", "S (sleeping)", "00000001800184e9"), Some(NickelState::Idle));
        assert_eq!(status("nickel", "R (running)", "00000001800184e9"), Some(NickelState::Busy));
        assert_eq!(status("nickel", "S (sleeping)", "00000001800184e8"), None);
        assert_eq!(status("sh", "S (sleeping)", "00000001800184e9"), None);
    }
}
