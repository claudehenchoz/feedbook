use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tracing::span::Id;

// ── Event contract ────────────────────────────────────────────────────────────
//
// Producers call the `record_*` / `cpu_timed` functions below; the layer
// matches on the same constants. This is the only place event kinds are named.

const KIND_CPU_TIME:        &str = "cpu_time";
const KIND_SEM_WAIT:        &str = "sem_wait";
const KIND_THROTTLE_WAIT:   &str = "throttle_wait";
const KIND_IMAGE_FAST_PATH: &str = "image_fast_path";
const KIND_IMAGE_SLOW_PATH: &str = "image_slow_path";

/// Runs `f` and attributes its thread CPU time to the current span
/// (reported as CPU% in `--report-times`).
pub fn cpu_timed<T>(f: impl FnOnce() -> T) -> T {
    let start = thread_cpu_time();
    let result = f();
    if let (Some(start), Some(end)) = (start, thread_cpu_time()) {
        let cpu_ms = end.saturating_sub(start).as_secs_f64() * 1000.0;
        tracing::debug!(kind = KIND_CPU_TIME, cpu_ms);
    }
    result
}

/// CPU time consumed so far by the calling thread, or `None` if the OS
/// can't report it (the span then simply has no CPU figure).
#[cfg(unix)]
fn thread_cpu_time() -> Option<Duration> {
    // Zero-initialized rather than a struct literal: on 32-bit musl with a
    // 64-bit time_t, `timespec` has private padding fields.
    let mut ts: libc::timespec = unsafe { std::mem::zeroed() };
    // SAFETY: `ts` is a valid, writable timespec for the duration of the call.
    let rc = unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut ts) };
    (rc == 0).then(|| Duration::new(ts.tv_sec as u64, ts.tv_nsec as u32))
}

#[cfg(windows)]
fn thread_cpu_time() -> Option<Duration> {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadTimes};
    let zero = || FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let (mut created, mut exited, mut kernel, mut user) = (zero(), zero(), zero(), zero());
    // SAFETY: GetCurrentThread returns a pseudo-handle valid for this thread;
    // all out-pointers reference live, writable FILETIMEs.
    let ok = unsafe { GetThreadTimes(GetCurrentThread(), &mut created, &mut exited, &mut kernel, &mut user) };
    // FILETIME counts 100 ns intervals; CPU time = kernel + user.
    let ticks = |t: FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
    (ok != 0).then(|| Duration::from_nanos((ticks(kernel) + ticks(user)) * 100))
}

#[cfg(not(any(unix, windows)))]
fn thread_cpu_time() -> Option<Duration> {
    None
}

/// Time spent waiting for an image-download permit.
pub fn record_sem_wait(wait: Duration) {
    tracing::debug!(kind = KIND_SEM_WAIT, wait_ms = wait.as_secs_f64() * 1000.0);
}

/// Time spent sleeping to respect the per-host request gap.
pub fn record_throttle_wait(host: &str, wait: Duration) {
    tracing::debug!(kind = KIND_THROTTLE_WAIT, host, wait_ms = wait.as_secs_f64() * 1000.0);
}

/// Which image-processing path an image took.
pub enum ImagePath {
    /// Shipped as downloaded (SVG, or JPEG/PNG already narrow enough).
    Fast,
    /// Decoded, possibly resized, re-encoded.
    Slow,
}

pub fn record_image_path(path: ImagePath) {
    match path {
        ImagePath::Fast => tracing::debug!(kind = KIND_IMAGE_FAST_PATH),
        ImagePath::Slow => tracing::debug!(kind = KIND_IMAGE_SLOW_PATH),
    }
}

// ── Layer ─────────────────────────────────────────────────────────────────────

struct ProfileState {
    spans:       HashMap<u64, (Instant, &'static str)>,
    cpu_pending: HashMap<u64, f64>,
    completed:   Vec<CompletedSpan>,
    wait_events: Vec<WaitEvent>,
    path_fast:   u64,
    path_slow:   u64,
}

struct CompletedSpan {
    name:   &'static str,
    wall:   Duration,
    cpu_ms: Option<f64>,
}

struct WaitEvent {
    kind: String,
    dur:  Duration,
}

#[derive(Clone)]
pub struct ProfileLayer {
    inner: Arc<Mutex<ProfileState>>,
}

#[derive(Clone)]
pub struct ProfileHandle {
    inner: Arc<Mutex<ProfileState>>,
}

pub fn new_profile_layer() -> (ProfileLayer, ProfileHandle) {
    let inner = Arc::new(Mutex::new(ProfileState {
        spans:       HashMap::new(),
        cpu_pending: HashMap::new(),
        completed:   Vec::new(),
        wait_events: Vec::new(),
        path_fast:   0,
        path_slow:   0,
    }));
    (ProfileLayer { inner: inner.clone() }, ProfileHandle { inner })
}

struct EventFields {
    kind:    Option<String>,
    host:    Option<String>,
    cpu_ms:  Option<f64>,
    wait_ms: Option<f64>,
}

impl tracing::field::Visit for EventFields {
    fn record_f64(&mut self, field: &tracing::field::Field, value: f64) {
        match field.name() {
            "cpu_ms"  => self.cpu_ms  = Some(value),
            "wait_ms" => self.wait_ms = Some(value),
            _ => {}
        }
    }
    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        match field.name() {
            "kind" => self.kind = Some(value.to_owned()),
            "host" => self.host = Some(value.to_owned()),
            _ => {}
        }
    }
    fn record_debug(&mut self, _: &tracing::field::Field, _: &dyn std::fmt::Debug) {}
    fn record_u64(&mut self, _: &tracing::field::Field, _: u64) {}
    fn record_i64(&mut self, _: &tracing::field::Field, _: i64) {}
    fn record_bool(&mut self, _: &tracing::field::Field, _: bool) {}
    fn record_error(&mut self, _: &tracing::field::Field, _: &(dyn std::error::Error + 'static)) {}
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for ProfileLayer {
    fn on_new_span(
        &self,
        attrs: &tracing::span::Attributes<'_>,
        id: &Id,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        let name = attrs.metadata().name();
        let mut state = self.inner.lock().unwrap();
        state.spans.insert(id.clone().into_u64(), (Instant::now(), name));
    }

    fn on_event(
        &self,
        event: &tracing::Event<'_>,
        ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        let mut fields = EventFields { kind: None, host: None, cpu_ms: None, wait_ms: None };
        event.record(&mut fields);

        let kind = match fields.kind.as_deref() {
            Some(k) => k,
            None => return,
        };

        let mut state = self.inner.lock().unwrap();
        match kind {
            KIND_CPU_TIME => {
                if let (Some(cpu_ms), Some(id)) = (fields.cpu_ms, ctx.current_span().id().cloned()) {
                    state.cpu_pending.insert(id.into_u64(), cpu_ms);
                }
            }
            KIND_SEM_WAIT => {
                if let Some(wait_ms) = fields.wait_ms {
                    state.wait_events.push(WaitEvent {
                        kind: "sem.images".to_owned(),
                        dur:  Duration::from_secs_f64(wait_ms / 1000.0),
                    });
                }
            }
            KIND_THROTTLE_WAIT => {
                if let Some(wait_ms) = fields.wait_ms {
                    let host = fields.host.unwrap_or_else(|| "unknown".to_owned());
                    state.wait_events.push(WaitEvent {
                        kind: format!("throttle.{host}"),
                        dur:  Duration::from_secs_f64(wait_ms / 1000.0),
                    });
                }
            }
            KIND_IMAGE_FAST_PATH => state.path_fast += 1,
            KIND_IMAGE_SLOW_PATH => state.path_slow += 1,
            _ => {}
        }
    }

    fn on_close(
        &self,
        id: Id,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        let id_u64 = id.into_u64();
        let mut state = self.inner.lock().unwrap();
        if let Some((start, name)) = state.spans.remove(&id_u64) {
            let wall = start.elapsed();
            let cpu_ms = state.cpu_pending.remove(&id_u64);
            state.completed.push(CompletedSpan { name, wall, cpu_ms });
        }
    }
}

fn fmt_dur(d: Duration) -> String {
    let secs = d.as_secs_f64();
    if secs >= 10.0 {
        format!("{secs:.1}s")
    } else if secs >= 1.0 {
        format!("{secs:.2}s")
    } else if secs >= 0.001 {
        format!("{:.0}ms", secs * 1000.0)
    } else {
        format!("{:.0}µs", secs * 1_000_000.0)
    }
}

impl ProfileHandle {
    pub fn print_summary(&self) {
        let state = self.inner.lock().unwrap();

        let mut by_name: HashMap<&'static str, Vec<Duration>> = HashMap::new();
        let mut cpu_total: HashMap<&'static str, f64> = HashMap::new();
        for span in &state.completed {
            by_name.entry(span.name).or_default().push(span.wall);
            if let Some(cpu_ms) = span.cpu_ms {
                *cpu_total.entry(span.name).or_insert(0.0) += cpu_ms;
            }
        }

        if by_name.is_empty() && state.wait_events.is_empty() {
            return;
        }

        let mut names: Vec<&'static str> = by_name.keys().copied().collect();
        names.sort_by(|a, b| {
            let ta: Duration = by_name[a].iter().sum();
            let tb: Duration = by_name[b].iter().sum();
            tb.cmp(&ta)
        });

        println!();
        println!("{:<24} {:>6}  {:>9}  {:>7}  {:>7}  {:>7}  {:>6}",
            "SPAN", "CALLS", "TOTAL", "MEAN", "P50", "P95", "CPU%");
        println!("{}", "─".repeat(73));

        for name in &names {
            let mut durs = by_name[name].clone();
            durs.sort();
            let count = durs.len();
            let total: Duration = durs.iter().sum();
            let mean = total / count as u32;
            let p50 = durs[count * 50 / 100];
            let p95 = durs[(count * 95 / 100).min(count - 1)];
            let cpu_pct = cpu_total.get(name).map(|&cpu_ms| {
                let wall_ms = total.as_secs_f64() * 1000.0;
                if wall_ms > 0.0 { format!("{:5.1}%", cpu_ms / wall_ms * 100.0) }
                else { "     -".to_string() }
            }).unwrap_or_else(|| "     -".to_string());

            println!("{:<24} {:>6}  {:>9}  {:>7}  {:>7}  {:>7}  {}",
                name, count,
                fmt_dur(total), fmt_dur(mean), fmt_dur(p50), fmt_dur(p95),
                cpu_pct);
        }

        // Wait table grouped by kind, sorted by total descending
        let mut wait_by_kind: HashMap<String, (u64, Duration)> = HashMap::new();
        for w in &state.wait_events {
            let e = wait_by_kind.entry(w.kind.clone()).or_default();
            e.0 += 1;
            e.1 += w.dur;
        }

        if !wait_by_kind.is_empty() {
            let mut kinds: Vec<String> = wait_by_kind.keys().cloned().collect();
            kinds.sort_by(|a, b| wait_by_kind[b].1.cmp(&wait_by_kind[a].1));

            println!();
            println!("{:<32} {:>7}  {:>9}  {:>7}", "WAIT", "CALLS", "TOTAL", "MEAN");
            println!("{}", "─".repeat(60));
            for kind in &kinds {
                let (count, total) = wait_by_kind[kind];
                let mean = if count > 0 { total / count as u32 } else { Duration::ZERO };
                println!("{:<32} {:>7}  {:>9}  {:>7}",
                    kind, count, fmt_dur(total), fmt_dur(mean));
            }
        }

        let fast = state.path_fast;
        let slow = state.path_slow;
        if fast + slow > 0 {
            println!();
            println!("IMAGE PATHS   fast: {fast}   slow: {slow}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tracing_subscriber::layer::SubscriberExt;

    /// Contract: every `record_*` producer is understood by the layer.
    #[test]
    fn recorded_events_reach_the_layer() {
        let (layer, handle) = new_profile_layer();
        let subscriber = tracing_subscriber::registry().with(layer);
        tracing::subscriber::with_default(subscriber, || {
            let span = tracing::info_span!("work");
            let _enter = span.enter();
            assert_eq!(cpu_timed(|| 41 + 1), 42);
            record_sem_wait(Duration::from_millis(3));
            record_throttle_wait("example.com", Duration::from_millis(5));
            record_image_path(ImagePath::Fast);
            record_image_path(ImagePath::Slow);
            record_image_path(ImagePath::Slow);
        });

        let state = handle.inner.lock().unwrap();
        let kinds: Vec<&str> = state.wait_events.iter().map(|w| w.kind.as_str()).collect();
        assert_eq!(kinds, ["sem.images", "throttle.example.com"]);
        assert_eq!((state.path_fast, state.path_slow), (1, 2));
        let work = state.completed.iter().find(|s| s.name == "work").expect("span recorded");
        assert!(work.cpu_ms.is_some(), "cpu_timed must attach CPU time to the current span");
    }
}
