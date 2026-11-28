//! The HTTP client used for all outbound requests, plus per-host politeness.
//!
//! `Http` bundles the shared `wreq::Client` (browser emulation, timeouts) with
//! per-host limits. Article pages go through `get_throttled` (spaced starts);
//! images go through `download_capped` (a few in flight per host, as a browser
//! loading a page would, and a size limit). One-off requests (the feed itself,
//! favicon discovery) use the plain client from `build_client`.

use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;
use std::time::{Duration, Instant};
use futures::StreamExt;
use tokio::sync::{Mutex, Semaphore};

/// Minimum gap between successive throttled requests to the same host.
const MIN_HOST_GAP: Duration = Duration::from_millis(200);

/// Most `download_capped` transfers in flight to one host.
const MAX_HOST_DOWNLOADS: usize = 4;

/// Redirect hops followed before giving up (feed links often go through a
/// tracking or http→https redirect).
const MAX_REDIRECTS: usize = 5;

#[derive(Clone)]
pub struct Http {
    client: wreq::Client,
    /// host → earliest instant the next throttled request may start.
    next_slot: Arc<Mutex<HashMap<String, Instant>>>,
    /// host → permits for `download_capped`.
    download_slots: Arc<Mutex<HashMap<String, Arc<Semaphore>>>>,
}

/// Why `download_capped` produced no body.
#[derive(Debug)]
pub enum DownloadError {
    Request(wreq::Error),
    Status(u16),
    TooLarge { limit: usize },
}

impl fmt::Display for DownloadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Request(e) => write!(f, "{e}"),
            Self::Status(code) => write!(f, "HTTP status {code}"),
            Self::TooLarge { limit } => write!(f, "larger than {} KB, skipped", limit / 1024),
        }
    }
}

impl Http {
    /// The production client: Firefox emulation, 10 s request / 5 s connect timeout.
    pub fn build_client() -> wreq::Result<wreq::Client> {
        wreq::Client::builder()
            .emulation(wreq_util::Emulation::Firefox139)
            .timeout(Duration::from_secs(10))
            .connect_timeout(Duration::from_secs(5))
            .redirect(wreq::redirect::Policy::limited(MAX_REDIRECTS))
            .build()
    }

    /// Wraps `client` with a fresh (empty) throttle.
    pub fn new(client: wreq::Client) -> Self {
        Self {
            client,
            next_slot: Arc::new(Mutex::new(HashMap::new())),
            download_slots: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// `GET url`, waiting as needed so requests to one host start at least
    /// `MIN_HOST_GAP` apart. The slot is reserved under the lock, so concurrent
    /// callers queue up instead of racing past the check; the lock is never held
    /// across an `.await`.
    pub async fn get_throttled(&self, url: &str) -> wreq::Result<wreq::Response> {
        if let Some(host) = crate::hostname::host(url) {
            let wait = {
                let mut slots = self.next_slot.lock().await;
                let now = Instant::now();
                let start = slots.get(&host).copied().filter(|t| *t > now).unwrap_or(now);
                slots.insert(host.clone(), start + MIN_HOST_GAP);
                start - now
            };
            if !wait.is_zero() {
                tokio::time::sleep(wait).await;
                crate::profile::record_throttle_wait(&host, wait);
            }
        }
        self.client.get(url).send().await
    }

    /// Downloads the body of `url`, with at most `MAX_HOST_DOWNLOADS` such
    /// transfers in flight per host and no start gap. Non-success statuses and
    /// bodies over `max_bytes` are errors; an oversized body is abandoned as
    /// soon as its size is known rather than read to the end.
    pub async fn download_capped(&self, url: &str, max_bytes: usize) -> Result<Vec<u8>, DownloadError> {
        let slots = match crate::hostname::host(url) {
            Some(host) => Some(
                self.download_slots.lock().await
                    .entry(host)
                    .or_insert_with(|| Arc::new(Semaphore::new(MAX_HOST_DOWNLOADS)))
                    .clone(),
            ),
            None => None,
        };
        let _permit = match &slots {
            Some(sem) => Some(sem.acquire().await.expect("download semaphore is never closed")),
            None => None,
        };

        let resp = self.client.get(url).send().await.map_err(DownloadError::Request)?;
        if !resp.status().is_success() {
            return Err(DownloadError::Status(resp.status().as_u16()));
        }
        let too_large = || DownloadError::TooLarge { limit: max_bytes };
        let declared = resp.content_length().unwrap_or(0) as usize;
        if declared > max_bytes {
            return Err(too_large());
        }
        let mut body = Vec::with_capacity(declared);
        let mut chunks = std::pin::pin!(resp.bytes_stream());
        while let Some(chunk) = chunks.next().await {
            let chunk = chunk.map_err(DownloadError::Request)?;
            if body.len() + chunk.len() > max_bytes {
                return Err(too_large());
            }
            body.extend_from_slice(&chunk);
        }
        Ok(body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use httpmock::prelude::*;

    fn mock_server() -> MockServer {
        let server = MockServer::start();
        server.mock(|when, then| {
            when.method(GET).path("/resource");
            then.status(200).body("ok");
        });
        server
    }

    #[tokio::test]
    async fn get_throttled_returns_response() {
        let server = mock_server();
        let http = Http::new(wreq::Client::new());
        let resp = http.get_throttled(&server.url("/resource")).await.unwrap();
        assert_eq!(resp.status().as_u16(), 200);
    }

    #[tokio::test]
    async fn sequential_requests_to_same_host_are_spaced() {
        let server = mock_server();
        let http = Http::new(wreq::Client::new());
        let url = server.url("/resource");

        let start = Instant::now();
        http.get_throttled(&url).await.unwrap();
        http.get_throttled(&url).await.unwrap();
        assert!(start.elapsed() >= MIN_HOST_GAP, "elapsed {:?}", start.elapsed());
    }

    /// Regression: the old check-then-set throttle let concurrent requests to one
    /// host all observe "no recent request" and go out together.
    #[tokio::test]
    async fn concurrent_requests_to_same_host_are_spaced() {
        let server = mock_server();
        let http = Http::new(wreq::Client::new());
        let url = server.url("/resource");

        let start = Instant::now();
        let (a, b, c) = tokio::join!(
            http.get_throttled(&url),
            http.get_throttled(&url),
            http.get_throttled(&url),
        );
        a.unwrap();
        b.unwrap();
        c.unwrap();
        assert!(start.elapsed() >= MIN_HOST_GAP * 2, "elapsed {:?}", start.elapsed());
    }

    #[tokio::test]
    async fn downloads_to_same_host_are_not_spaced() {
        let server = mock_server();
        let http = Http::new(wreq::Client::new());
        let url = server.url("/resource");

        let start = Instant::now();
        for _ in 0..4 {
            assert_eq!(http.download_capped(&url, 1024).await.unwrap(), b"ok");
        }
        assert!(start.elapsed() < MIN_HOST_GAP * 3, "elapsed {:?}", start.elapsed());
    }

    #[tokio::test]
    async fn download_rejects_error_status_and_oversized_body() {
        let server = mock_server();
        server.mock(|when, then| {
            when.method(GET).path("/missing");
            then.status(404).body("<html>not here</html>");
        });
        let http = Http::new(wreq::Client::new());

        let missing = http.download_capped(&server.url("/missing"), 1024).await;
        assert!(matches!(missing, Err(DownloadError::Status(404))), "{missing:?}");
        let big = http.download_capped(&server.url("/resource"), 1).await;
        assert!(matches!(big, Err(DownloadError::TooLarge { limit: 1 })), "{big:?}");
    }

    #[tokio::test]
    async fn production_client_follows_redirects() {
        let server = mock_server();
        server.mock(|when, then| {
            when.method(GET).path("/moved");
            then.status(302).header("Location", "/resource");
        });
        let http = Http::new(Http::build_client().unwrap());
        let resp = http.get_throttled(&server.url("/moved")).await.unwrap();
        assert_eq!(resp.status().as_u16(), 200);
        assert_eq!(resp.text().await.unwrap(), "ok");
    }

    #[tokio::test]
    async fn clones_share_the_throttle() {
        let server = mock_server();
        let http = Http::new(wreq::Client::new());
        let url = server.url("/resource");

        let start = Instant::now();
        http.get_throttled(&url).await.unwrap();
        http.clone().get_throttled(&url).await.unwrap();
        assert!(start.elapsed() >= MIN_HOST_GAP, "elapsed {:?}", start.elapsed());
    }
}
