//! The HTTP client used for all outbound requests, plus per-host politeness.
//!
//! `Http` bundles the shared `wreq::Client` (browser emulation, timeouts) with a
//! per-host throttle. Article and image downloads go through `get_throttled`;
//! one-off requests (the feed itself, favicon discovery) use the plain client
//! from `build_client`.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

/// Minimum gap between successive throttled requests to the same host.
const MIN_HOST_GAP: Duration = Duration::from_millis(200);

#[derive(Clone)]
pub struct Http {
    client: wreq::Client,
    /// host → earliest instant the next throttled request may start.
    next_slot: Arc<Mutex<HashMap<String, Instant>>>,
}

impl Http {
    /// The production client: Firefox emulation, 10 s request / 5 s connect timeout.
    pub fn build_client() -> wreq::Result<wreq::Client> {
        wreq::Client::builder()
            .emulation(wreq_util::Emulation::Firefox139)
            .timeout(Duration::from_secs(10))
            .connect_timeout(Duration::from_secs(5))
            .build()
    }

    /// Wraps `client` with a fresh (empty) throttle.
    pub fn new(client: wreq::Client) -> Self {
        Self { client, next_slot: Arc::new(Mutex::new(HashMap::new())) }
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
