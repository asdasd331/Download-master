//! Global token-bucket speed limiter shared by every segment of every download.
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Longest single sleep; keeps live limit changes (and unlimited) responsive.
const MAX_SLEEP: Duration = Duration::from_millis(100);
/// Smallest burst allowance in bytes.
const MIN_BURST: f64 = 16.0 * 1024.0;

pub(crate) struct Limiter {
    /// Bytes per second; 0 = unlimited.
    rate: AtomicU64,
    bucket: Mutex<Bucket>,
}

struct Bucket {
    /// May go negative: consumers take what they received and then wait off the debt.
    tokens: f64,
    last: Instant,
    rate: u64,
}

impl Limiter {
    pub(crate) fn new() -> Self {
        Limiter { rate: AtomicU64::new(0), bucket: Mutex::new(Bucket { tokens: 0.0, last: Instant::now(), rate: 0 }) }
    }

    /// KiB/s, 0 = unlimited. Takes effect immediately, also for tasks already waiting.
    pub(crate) fn set_limit_kib(&self, kib: u64) {
        self.rate.store(kib.saturating_mul(1024), Ordering::Relaxed);
    }

    /// Accounts for `n` bytes and waits until the global budget allows them.
    pub(crate) async fn acquire(&self, n: u64) {
        let rate = self.rate.load(Ordering::Relaxed);
        if rate == 0 || n == 0 {
            return;
        }
        {
            let mut b = self.lock();
            b.refill(rate);
            b.tokens -= n as f64;
        }
        loop {
            let wait = {
                let rate = self.rate.load(Ordering::Relaxed);
                if rate == 0 {
                    return;
                }
                let mut b = self.lock();
                b.refill(rate);
                if b.tokens >= 0.0 {
                    return;
                }
                Duration::from_secs_f64(-b.tokens / rate as f64).min(MAX_SLEEP)
            };
            tokio::time::sleep(wait).await;
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Bucket> {
        self.bucket.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Bucket {
    fn refill(&mut self, rate: u64) {
        let now = Instant::now();
        if self.rate != rate {
            // New limit: forget accumulated credit (keep debt so a lowered limit bites at once).
            self.rate = rate;
            self.tokens = self.tokens.min(0.0);
            self.last = now;
            return;
        }
        let elapsed = now.duration_since(self.last).as_secs_f64();
        self.last = now;
        let burst = (rate as f64 / 4.0).max(MIN_BURST);
        self.tokens = (self.tokens + elapsed * rate as f64).min(burst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits_throughput() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
        rt.block_on(async {
            let l = Limiter::new();
            l.set_limit_kib(256); // 256 KiB/s
            let start = Instant::now();
            for _ in 0..32 {
                l.acquire(8 * 1024).await; // 256 KiB total
            }
            let el = start.elapsed();
            assert!(el >= Duration::from_millis(800), "too fast: {el:?}");
            assert!(el <= Duration::from_millis(2500), "too slow: {el:?}");
            // Unlimited: immediate.
            l.set_limit_kib(0);
            let start = Instant::now();
            l.acquire(100 * 1024 * 1024).await;
            assert!(start.elapsed() < Duration::from_millis(50));
        });
    }
}
