//! Segment planning and the per-segment transfer task.
use super::http::{classify_reqwest, classify_status, parse_content_range, NetError};
use super::Shared;
use crate::model::Segment;
use futures_util::StreamExt;
use reqwest::header::{CONTENT_RANGE, RANGE};
use reqwest::StatusCode;
use std::fs::File;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::watch;

/// Segments are never planned smaller than this.
pub(crate) const MIN_SEGMENT: u64 = 1024 * 1024;
/// Attempts per segment (and for the probe) before giving up.
pub(crate) const MAX_ATTEMPTS: u32 = 5;
/// Write buffer per segment.
const FLUSH_BYTES: usize = 256 * 1024;
const FLUSH_INTERVAL: Duration = Duration::from_millis(250);

/// Splits `total` bytes into up to `connections` contiguous segments of at least
/// `MIN_SEGMENT` bytes (one segment for small files, none for empty ones).
pub(crate) fn split_segments(total: u64, connections: u8) -> Vec<Segment> {
    if total == 0 {
        return Vec::new();
    }
    let max_by_size = (total / MIN_SEGMENT).max(1);
    let n = u64::from(connections.clamp(1, 16)).min(max_by_size);
    let base = total / n;
    let rem = total % n;
    let mut out = Vec::with_capacity(n as usize);
    let mut start = 0;
    for i in 0..n {
        let len = base + u64::from(i < rem);
        out.push(Segment { start, end: start + len - 1, downloaded: 0 });
        start += len;
    }
    out
}

/// Saved segments can be resumed if they tile [0, total) exactly and are self-consistent.
pub(crate) fn segments_valid(segs: &[Segment], total: u64) -> bool {
    if segs.is_empty() || total == 0 {
        return false;
    }
    let mut next = 0u64;
    for s in segs {
        if s.start != next || s.end < s.start || s.downloaded > s.len() {
            return false;
        }
        next = s.end + 1;
    }
    next == total
}

/// Runtime state of one segment. `end == None` means "until EOF" (unknown size).
pub(crate) struct SegRt {
    pub start: u64,
    pub end: Option<u64>,
    pub done: AtomicU64,
}

impl SegRt {
    pub fn complete(&self) -> bool {
        match self.end {
            Some(end) => self.start + self.done.load(Ordering::Relaxed) > end,
            None => false,
        }
    }

    pub fn report(&self) -> Segment {
        let done = self.done.load(Ordering::Relaxed);
        let end = self.end.unwrap_or(self.start + done.max(1) - 1);
        Segment { start: self.start, end, downloaded: done }
    }
}

/// Everything segment tasks of one job share.
pub(crate) struct JobCtx {
    pub shared: Arc<Shared>,
    pub client: reqwest::Client,
    pub url: String,
    pub part: PathBuf,
    /// Requests carry a Range header (server supports ranges).
    pub ranged: bool,
    pub segs: Vec<SegRt>,
    /// Set once the first body bytes arrive.
    pub flowing: AtomicBool,
    /// Signalled when `flowing` first becomes true.
    pub first_data: tokio::sync::Notify,
}

impl JobCtx {
    pub fn total_done(&self) -> u64 {
        self.segs.iter().map(|s| s.done.load(Ordering::Relaxed)).sum()
    }
    pub fn report(&self) -> Vec<Segment> {
        self.segs.iter().map(SegRt::report).collect()
    }
}

#[derive(Debug)]
pub(crate) enum SegError {
    Stopped,
    /// Server ignored the Range header (200 or mismatching Content-Range).
    RangeIgnored,
    Failed(String),
}

enum AttemptError {
    Stopped,
    Fatal(SegError),
    Transient(String),
}

/// Downloads segment `idx` until complete, stopped, or out of retries.
pub(crate) async fn run_segment(ctx: Arc<JobCtx>, idx: usize, mut stop: watch::Receiver<bool>) -> Result<(), SegError> {
    let Some(seg) = ctx.segs.get(idx) else { return Ok(()) };
    let part = ctx.part.clone();
    let file = match blocking(move || std::fs::OpenOptions::new().write(true).open(&part)).await {
        Ok(f) => Arc::new(f),
        Err(e) => return Err(SegError::Failed(format!("cannot open partial file: {e}"))),
    };
    let mut failures = 0u32;
    loop {
        if *stop.borrow() {
            return Err(SegError::Stopped);
        }
        if seg.complete() {
            return Ok(());
        }
        if !ctx.ranged {
            // No ranges: every attempt restarts from the beginning.
            seg.done.store(0, Ordering::Relaxed);
        }
        let before = seg.done.load(Ordering::Relaxed);
        match attempt(&ctx, seg, &file, &mut stop).await {
            Ok(()) => return Ok(()),
            Err(AttemptError::Stopped) => return Err(SegError::Stopped),
            Err(AttemptError::Fatal(e)) => return Err(e),
            Err(AttemptError::Transient(msg)) => {
                if seg.done.load(Ordering::Relaxed) > before {
                    failures = 0; // progress was made: the connection is not hopeless
                }
                failures += 1;
                tracing::debug!(segment = idx, attempt = failures, "segment error: {msg}");
                if failures >= MAX_ATTEMPTS {
                    return Err(SegError::Failed(format!("{msg} (gave up after {MAX_ATTEMPTS} attempts)")));
                }
                let delay = backoff(ctx.shared.cfg.retry_base, failures, idx as u64);
                tokio::select! {
                    _ = tokio::time::sleep(delay) => {}
                    _ = stopped(&mut stop) => return Err(SegError::Stopped),
                }
            }
        }
    }
}

async fn attempt(ctx: &JobCtx, seg: &SegRt, file: &Arc<File>, stop: &mut watch::Receiver<bool>) -> Result<(), AttemptError> {
    let offset = seg.start + seg.done.load(Ordering::Relaxed);
    let mut req = ctx.client.get(&ctx.url);
    if ctx.ranged {
        let range = match seg.end {
            Some(end) => format!("bytes={offset}-{end}"),
            None => format!("bytes={offset}-"),
        };
        req = req.header(RANGE, range);
    }
    let resp = tokio::select! {
        r = req.send() => r,
        _ = stopped(stop) => return Err(AttemptError::Stopped),
    };
    let resp = resp.map_err(|e| net(classify_reqwest(&e)))?;
    let status = resp.status();
    if ctx.ranged {
        if status == StatusCode::OK {
            return Err(AttemptError::Fatal(SegError::RangeIgnored));
        }
        if status != StatusCode::PARTIAL_CONTENT {
            return Err(net(classify_status(status)));
        }
        let cr = resp.headers().get(CONTENT_RANGE).and_then(|v| parse_content_range(&String::from_utf8_lossy(v.as_bytes())));
        if let Some((start, _, _)) = cr {
            if start != offset {
                return Err(AttemptError::Fatal(SegError::RangeIgnored));
            }
        }
    } else if !status.is_success() {
        return Err(net(classify_status(status)));
    }

    // Bytes this response may contribute (None = until EOF).
    let limit = seg.end.map(|end| end + 1 - offset);
    let idle = ctx.shared.cfg.idle_timeout;
    let mut stream = resp.bytes_stream();
    let mut w = Writer { file: file.clone(), buf: Vec::with_capacity(FLUSH_BYTES), pos: offset, last: Instant::now() };
    let mut received = 0u64;
    loop {
        let next = tokio::select! {
            biased;
            _ = stopped(stop) => {
                w.flush(seg).await?;
                return Err(AttemptError::Stopped);
            }
            r = tokio::time::timeout(idle, stream.next()) => r,
        };
        let chunk = match next {
            Err(_) => {
                w.flush(seg).await?;
                return Err(AttemptError::Transient("no data received for too long".into()));
            }
            Ok(None) => {
                w.flush(seg).await?;
                return match limit {
                    Some(l) if received < l => Err(AttemptError::Transient("connection closed early".into())),
                    _ => Ok(()),
                };
            }
            Ok(Some(Err(e))) => {
                w.flush(seg).await?;
                return Err(net(classify_reqwest(&e)));
            }
            Ok(Some(Ok(c))) => c,
        };
        let mut data = &chunk[..];
        if let Some(l) = limit {
            let left = (l - received) as usize;
            if data.len() > left {
                data = &data[..left];
            }
        }
        if data.is_empty() {
            continue;
        }
        if !ctx.flowing.swap(true, Ordering::Relaxed) {
            ctx.first_data.notify_one();
        }
        w.buf.extend_from_slice(data);
        received += data.len() as u64;
        if w.buf.len() >= FLUSH_BYTES || w.last.elapsed() >= FLUSH_INTERVAL {
            w.flush(seg).await?;
        }
        tokio::select! {
            _ = ctx.shared.limiter.acquire(data.len() as u64) => {}
            _ = stopped(stop) => {
                w.flush(seg).await?;
                return Err(AttemptError::Stopped);
            }
        }
        if limit.is_some_and(|l| received >= l) {
            w.flush(seg).await?;
            return Ok(());
        }
    }
}

/// Resolves once the job asked its segments to stop (or the job is gone).
async fn stopped(stop: &mut watch::Receiver<bool>) {
    let _ = stop.wait_for(|s| *s).await;
}

fn net(e: NetError) -> AttemptError {
    match e {
        NetError::Transient(m) => AttemptError::Transient(m),
        NetError::Permanent(m) => AttemptError::Fatal(SegError::Failed(m)),
    }
}

struct Writer {
    file: Arc<File>,
    buf: Vec<u8>,
    pos: u64,
    last: Instant,
}

impl Writer {
    /// Writes the buffer at its position and only then counts it as downloaded.
    async fn flush(&mut self, seg: &SegRt) -> Result<(), AttemptError> {
        self.last = Instant::now();
        if self.buf.is_empty() {
            return Ok(());
        }
        let buf = std::mem::take(&mut self.buf);
        let file = self.file.clone();
        let pos = self.pos;
        let res = blocking(move || write_all_at(&file, &buf, pos).map(|_| buf)).await;
        match res {
            Ok(mut buf) => {
                let n = buf.len() as u64;
                self.pos += n;
                seg.done.fetch_add(n, Ordering::Relaxed);
                buf.clear();
                self.buf = buf;
                Ok(())
            }
            Err(e) => Err(AttemptError::Fatal(SegError::Failed(format!("write error: {e}")))),
        }
    }
}

/// Runs blocking file I/O off the async workers.
pub(crate) async fn blocking<T: Send + 'static>(f: impl FnOnce() -> io::Result<T> + Send + 'static) -> io::Result<T> {
    match tokio::task::spawn_blocking(f).await {
        Ok(r) => r,
        Err(e) => Err(io::Error::other(format!("background task failed: {e}"))),
    }
}

/// Positional write of the whole buffer (no shared cursor between segment handles).
pub(crate) fn write_all_at(file: &File, mut buf: &[u8], mut pos: u64) -> io::Result<()> {
    while !buf.is_empty() {
        #[cfg(windows)]
        let n = std::os::windows::fs::FileExt::seek_write(file, buf, pos)?;
        #[cfg(unix)]
        let n = std::os::unix::fs::FileExt::write_at(file, buf, pos)?;
        #[cfg(not(any(windows, unix)))]
        let n = {
            use std::io::{Seek, SeekFrom, Write};
            let mut f = file;
            f.seek(SeekFrom::Start(pos))?;
            f.write(buf)?
        };
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::WriteZero, "disk refused to write data"));
        }
        buf = &buf[n..];
        pos += n as u64;
    }
    Ok(())
}

/// Exponential backoff with jitter: base * 2^(attempt-1), capped at 30 s, +-25 %.
pub(crate) fn backoff(base: Duration, attempt: u32, salt: u64) -> Duration {
    let exp = base.saturating_mul(1u32 << attempt.saturating_sub(1).min(10));
    let exp = exp.min(Duration::from_secs(30));
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as u64)
        .unwrap_or(0);
    // xorshift on time + salt -> [0.75, 1.25)
    let mut x = nanos ^ salt.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0x2545_F491_4F6C_DD1D;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    let factor = 0.75 + (x % 1000) as f64 / 2000.0;
    exp.mul_f64(factor)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check_tiling(segs: &[Segment], total: u64) {
        assert!(segments_valid(segs, total), "{segs:?}");
    }

    #[test]
    fn split_basic() {
        let segs = split_segments(8 * MIN_SEGMENT, 4);
        assert_eq!(segs.len(), 4);
        check_tiling(&segs, 8 * MIN_SEGMENT);
        assert!(segs.iter().all(|s| s.len() == 2 * MIN_SEGMENT));
    }

    #[test]
    fn split_remainder_and_limits() {
        let total = 4 * MIN_SEGMENT + 123;
        let segs = split_segments(total, 4);
        assert_eq!(segs.len(), 4);
        check_tiling(&segs, total);
        let lens: Vec<u64> = segs.iter().map(Segment::len).collect();
        assert!(lens.iter().max().unwrap() - lens.iter().min().unwrap() <= 1);

        // Small files get fewer segments.
        assert_eq!(split_segments(3 * MIN_SEGMENT - 1, 8).len(), 2);
        assert_eq!(split_segments(100, 8), vec![Segment { start: 0, end: 99, downloaded: 0 }]);
        assert_eq!(split_segments(1, 4), vec![Segment { start: 0, end: 0, downloaded: 0 }]);
        assert!(split_segments(0, 4).is_empty());
        // connections clamped to 1..=16
        assert_eq!(split_segments(100 * MIN_SEGMENT, 0).len(), 1);
        assert_eq!(split_segments(100 * MIN_SEGMENT, 200).len(), 16);
        check_tiling(&split_segments(100 * MIN_SEGMENT + 7, 16), 100 * MIN_SEGMENT + 7);
    }

    #[test]
    fn validity() {
        let ok = vec![Segment { start: 0, end: 9, downloaded: 10 }, Segment { start: 10, end: 19, downloaded: 3 }];
        assert!(segments_valid(&ok, 20));
        assert!(!segments_valid(&ok, 21));
        assert!(!segments_valid(&[], 20));
        let gap = vec![Segment { start: 0, end: 9, downloaded: 0 }, Segment { start: 11, end: 19, downloaded: 0 }];
        assert!(!segments_valid(&gap, 20));
        let over = vec![Segment { start: 0, end: 9, downloaded: 11 }];
        assert!(!segments_valid(&over, 10));
    }

    #[test]
    fn backoff_grows_and_is_capped() {
        let base = Duration::from_millis(500);
        let b1 = backoff(base, 1, 0);
        assert!(b1 >= Duration::from_millis(375) && b1 <= Duration::from_millis(625));
        let b3 = backoff(base, 3, 1);
        assert!(b3 >= Duration::from_millis(1500) && b3 <= Duration::from_millis(2500));
        assert!(backoff(base, 30, 2) <= Duration::from_millis(37_500));
    }

    #[test]
    fn positional_writes() {
        let path = std::env::temp_dir().join(format!("dm-engine-pw-{}.bin", std::process::id()));
        let f = File::create(&path).unwrap();
        f.set_len(10).unwrap();
        let g = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        write_all_at(&g, b"world", 5).unwrap();
        write_all_at(&f, b"hello", 0).unwrap();
        drop((f, g));
        assert_eq!(std::fs::read(&path).unwrap(), b"helloworld");
        let _ = std::fs::remove_file(&path);
    }
}
