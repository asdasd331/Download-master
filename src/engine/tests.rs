//! Integration tests against a tiny local HTTP/1.1 server (no external network).
use super::*;
use crate::model::Category;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::sync::mpsc::{channel, Receiver};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

#[derive(Clone)]
struct ServerCfg {
    data: Arc<Vec<u8>>,
    /// Honour Range requests (206); otherwise always 200 with the full body.
    ranges: Arc<AtomicBool>,
    /// Number of large responses still to cut off halfway.
    drops: Arc<AtomicUsize>,
    /// Ranges are advertised and honoured for `bytes=0-0`, but data GETs get a 200.
    ignore_data_ranges: Arc<AtomicBool>,
    head_allowed: bool,
    disposition: Option<String>,
    /// Answer every request with this status (no body).
    fail_status: Option<u16>,
    requests: Arc<AtomicUsize>,
}

impl ServerCfg {
    fn new(len: usize) -> Self {
        let data: Vec<u8> = (0..len).map(|i| (i.wrapping_mul(31) ^ (i >> 9)) as u8).collect();
        ServerCfg {
            data: Arc::new(data),
            ranges: Arc::new(AtomicBool::new(true)),
            drops: Arc::new(AtomicUsize::new(0)),
            ignore_data_ranges: Arc::new(AtomicBool::new(false)),
            head_allowed: true,
            disposition: None,
            fail_status: None,
            requests: Arc::new(AtomicUsize::new(0)),
        }
    }
}

async fn serve(listener: TcpListener, cfg: ServerCfg) {
    while let Ok((sock, _)) = listener.accept().await {
        let cfg = cfg.clone();
        tokio::spawn(async move {
            let _ = handle(sock, cfg).await;
        });
    }
}

async fn handle(mut sock: TcpStream, cfg: ServerCfg) -> std::io::Result<()> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 2048];
    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
        let n = sock.read(&mut tmp).await?;
        if n == 0 || buf.len() > 32 * 1024 {
            return Ok(());
        }
        buf.extend_from_slice(&tmp[..n]);
    }
    cfg.requests.fetch_add(1, Ordering::SeqCst);
    let text = String::from_utf8_lossy(&buf).to_string();
    let mut lines = text.split("\r\n");
    let method = lines.next().unwrap_or("").split(' ').next().unwrap_or("").to_string();
    let mut range: Option<(u64, Option<u64>)> = None;
    for l in lines {
        if let Some((k, v)) = l.split_once(':') {
            if k.trim().eq_ignore_ascii_case("range") {
                let v = v.trim().trim_start_matches("bytes=");
                if let Some((a, b)) = v.split_once('-') {
                    range = a.parse().ok().map(|a| (a, b.parse().ok()));
                }
            }
        }
    }
    if let Some(code) = cfg.fail_status {
        let head = format!("HTTP/1.1 {code} Nope\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        return sock.write_all(head.as_bytes()).await;
    }
    if method == "HEAD" && !cfg.head_allowed {
        return sock.write_all(b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
    }
    let len = cfg.data.len() as u64;
    let ranges = cfg.ranges.load(Ordering::SeqCst);
    let honour = ranges && !(cfg.ignore_data_ranges.load(Ordering::SeqCst) && range != Some((0, Some(0))));
    let mut head = String::new();
    let (start, end) = match range {
        Some((a, b)) if honour && a < len => {
            let e = b.unwrap_or(len - 1).min(len - 1);
            head.push_str("HTTP/1.1 206 Partial Content\r\n");
            head.push_str(&format!("Content-Range: bytes {a}-{e}/{len}\r\n"));
            (a, e)
        }
        _ => {
            head.push_str("HTTP/1.1 200 OK\r\n");
            (0, len.saturating_sub(1))
        }
    };
    let body_len = if len == 0 { 0 } else { end - start + 1 };
    head.push_str(&format!("Content-Length: {body_len}\r\n"));
    if ranges {
        head.push_str("Accept-Ranges: bytes\r\n");
    }
    if let Some(d) = &cfg.disposition {
        head.push_str(&format!("Content-Disposition: {d}\r\n"));
    }
    head.push_str("Connection: close\r\n\r\n");
    sock.write_all(head.as_bytes()).await?;
    if method == "HEAD" || body_len == 0 {
        return Ok(());
    }
    let body = &cfg.data[start as usize..=end as usize];
    let cut = body.len() > 64 * 1024 && take_one(&cfg.drops);
    let body = if cut { &body[..body.len() / 2] } else { body };
    for chunk in body.chunks(16 * 1024) {
        sock.write_all(chunk).await?;
    }
    if cut {
        // Abrupt close mid-body.
        drop(sock);
        return Ok(());
    }
    sock.flush().await
}

/// Decrements `n` if positive; true if it did.
fn take_one(n: &AtomicUsize) -> bool {
    let mut cur = n.load(Ordering::SeqCst);
    while cur > 0 {
        match n.compare_exchange(cur, cur - 1, Ordering::SeqCst, Ordering::SeqCst) {
            Ok(_) => return true,
            Err(actual) => cur = actual,
        }
    }
    false
}

struct Harness {
    engine: Engine,
    rx: Receiver<EngineEvent>,
    cfg: ServerCfg,
    url: String,
    dir: PathBuf,
    // Last: dropped after the engine; drives server + engine tasks.
    _rt: tokio::runtime::Runtime,
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn harness(tag: &str, cfg: ServerCfg) -> Harness {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(4).enable_all().build().unwrap();
    let listener = rt.block_on(TcpListener::bind("127.0.0.1:0")).unwrap();
    let addr = listener.local_addr().unwrap();
    rt.spawn(serve(listener, cfg.clone()));
    let (tx, rx) = channel();
    let engine_cfg = Config {
        retry_base: Duration::from_millis(20),
        idle_timeout: Duration::from_secs(5),
        progress_interval: Duration::from_millis(100),
        use_proxy: false,
    };
    let engine = Engine::with_config(rt.handle().clone(), tx, Arc::new(|| {}), "test-agent".into(), engine_cfg);
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let dir = std::env::temp_dir().join(format!("dm-engine-{}-{tag}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    Harness { engine, rx, cfg, url: format!("http://{addr}/files/data.bin"), dir, _rt: rt }
}

impl Harness {
    fn download(&self, id: DownloadId, connections: u8) -> Download {
        Download {
            id,
            url: self.url.clone(),
            file_name: "data.bin".into(),
            save_dir: self.dir.clone(),
            total: None,
            downloaded: 0,
            status: Status::Queued,
            category: Category::General,
            connections,
            resumable: false,
            segments: Vec::new(),
            added_at: 0,
            speed_bps: 0,
        }
    }

    /// Collects events until a terminal status for `id` matching `pred` arrives.
    fn wait_status(&self, pred: impl Fn(&Status) -> bool, timeout: Duration) -> Vec<EngineEvent> {
        let deadline = Instant::now() + timeout;
        let mut out = Vec::new();
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.rx.recv_timeout(left) {
                Ok(ev) => {
                    let hit = matches!(&ev, EngineEvent::Status { status, .. } if pred(status));
                    out.push(ev);
                    if hit {
                        return out;
                    }
                }
                Err(_) => panic!("timed out waiting for status; events so far: {out:?}"),
            }
        }
    }
}

fn last_segments(events: &[EngineEvent]) -> Vec<Segment> {
    events
        .iter()
        .rev()
        .find_map(|e| match e {
            EngineEvent::Progress { segments, .. } => Some(segments.clone()),
            EngineEvent::Meta { segments, .. } => Some(segments.clone()),
            _ => None,
        })
        .unwrap_or_default()
}

fn meta(events: &[EngineEvent]) -> (Option<u64>, Option<String>, bool, Vec<Segment>) {
    events
        .iter()
        .rev()
        .find_map(|e| match e {
            EngineEvent::Meta { total, file_name, resumable, segments, .. } => {
                Some((*total, file_name.clone(), *resumable, segments.clone()))
            }
            _ => None,
        })
        .expect("no Meta event")
}

fn is_completed(s: &Status) -> bool {
    *s == Status::Completed
}

fn no_failure(events: &[EngineEvent]) {
    for e in events {
        if let EngineEvent::Status { status: Status::Failed(m), .. } = e {
            panic!("download failed: {m}");
        }
    }
}

const MB: usize = 1024 * 1024;

#[test]
fn segmented_download_is_byte_exact() {
    let mut cfg = ServerCfg::new(4 * MB + 12345);
    cfg.disposition = Some("attachment; filename=\"x.bin\"; filename*=UTF-8''r%C3%A9sum%C3%A9%2F..%5Cfinal.bin".into());
    let h = harness("full", cfg);
    h.engine.send(EngineCmd::Start(h.download(1, 4)));
    let ev = h.wait_status(|s| is_completed(s) || matches!(s, Status::Failed(_)), Duration::from_secs(30));
    no_failure(&ev);
    let (total, name, resumable, segs) = meta(&ev);
    assert_eq!(total, Some(h.cfg.data.len() as u64));
    // filename* wins, decoded, and only its last path component survives.
    assert_eq!(name.as_deref(), Some("final.bin"));
    assert!(resumable);
    assert_eq!(segs.len(), 4);
    assert!(matches!(ev.first(), Some(EngineEvent::Status { status: Status::Connecting, .. })));
    assert!(ev.iter().any(|e| matches!(e, EngineEvent::Status { status: Status::Downloading, .. })));
    // Final progress precedes Completed and is full.
    let fin = last_segments(&ev);
    assert_eq!(fin.iter().map(|s| s.downloaded).sum::<u64>(), h.cfg.data.len() as u64);
    // Engine keeps the original name; the manager renames per Meta.
    let got = std::fs::read(h.dir.join("data.bin")).unwrap();
    assert!(got == *h.cfg.data, "content mismatch");
    assert!(!h.dir.join("data.bin.dmpart").exists());
}

#[test]
fn survives_dropped_connections() {
    let cfg = ServerCfg::new(3 * MB);
    cfg.drops.store(3, Ordering::SeqCst);
    let h = harness("drops", cfg);
    h.engine.send(EngineCmd::Start(h.download(2, 4)));
    let ev = h.wait_status(|s| is_completed(s) || matches!(s, Status::Failed(_)), Duration::from_secs(30));
    no_failure(&ev);
    assert_eq!(h.cfg.drops.load(Ordering::SeqCst), 0, "server should have dropped 3 connections");
    assert!(std::fs::read(h.dir.join("data.bin")).unwrap() == *h.cfg.data);
}

#[test]
fn non_resumable_server_single_stream() {
    let mut cfg = ServerCfg::new(2 * MB + 7);
    cfg.ranges.store(false, Ordering::SeqCst);
    cfg.head_allowed = false; // forces the GET Range probe
    // First cut hits the (abandoned) probe GET, the second the data stream -> restart from 0.
    cfg.drops.store(2, Ordering::SeqCst);
    let h = harness("norange", cfg);
    h.engine.send(EngineCmd::Start(h.download(3, 8)));
    let ev = h.wait_status(|s| is_completed(s) || matches!(s, Status::Failed(_)), Duration::from_secs(30));
    no_failure(&ev);
    let (total, _, resumable, segs) = meta(&ev);
    assert_eq!(total, Some(h.cfg.data.len() as u64));
    assert!(!resumable);
    assert_eq!(segs.len(), 1);
    assert!(std::fs::read(h.dir.join("data.bin")).unwrap() == *h.cfg.data);
}

#[test]
fn permanent_error_fails_fast() {
    let mut cfg = ServerCfg::new(10);
    cfg.fail_status = Some(404);
    let h = harness("404", cfg);
    let start = Instant::now();
    h.engine.send(EngineCmd::Start(h.download(4, 4)));
    let ev = h.wait_status(|s| matches!(s, Status::Failed(_) | Status::Completed), Duration::from_secs(10));
    match ev.last() {
        Some(EngineEvent::Status { status: Status::Failed(m), .. }) => assert!(m.contains("404"), "{m}"),
        other => panic!("expected failure, got {other:?}"),
    }
    assert!(start.elapsed() < Duration::from_secs(3));
    assert!(h.cfg.requests.load(Ordering::SeqCst) <= 2, "no retries for 404");
}

#[test]
fn transient_errors_retry_then_fail() {
    let mut cfg = ServerCfg::new(10);
    cfg.fail_status = Some(503);
    let h = harness("503", cfg);
    h.engine.send(EngineCmd::Start(h.download(5, 1)));
    let ev = h.wait_status(|s| matches!(s, Status::Failed(_) | Status::Completed), Duration::from_secs(20));
    assert!(matches!(ev.last(), Some(EngineEvent::Status { status: Status::Failed(m), .. }) if m.contains("503")));
    // HEAD + GET probe per attempt, 5 attempts.
    assert!(h.cfg.requests.load(Ordering::SeqCst) >= MAX_ATTEMPTS as usize);
}

#[test]
fn pause_resume_and_speed_limit() {
    let h = harness("pause", ServerCfg::new(4 * MB));
    let total = h.cfg.data.len() as u64;
    h.engine.send(EngineCmd::SetSpeedLimit(1024)); // 1 MiB/s
    let d = h.download(6, 4);
    h.engine.send(EngineCmd::Start(d.clone()));
    h.engine.send(EngineCmd::Start(d.clone())); // duplicate start is ignored
    std::thread::sleep(Duration::from_millis(1200));
    h.engine.send(EngineCmd::Pause(6));
    let ev = h.wait_status(|s| matches!(s, Status::Paused | Status::Failed(_) | Status::Completed), Duration::from_secs(10));
    no_failure(&ev);
    assert!(matches!(ev.last(), Some(EngineEvent::Status { status: Status::Paused, .. })));
    // Exactly one transfer ran despite the duplicate Start.
    assert_eq!(ev.iter().filter(|e| matches!(e, EngineEvent::Meta { .. })).count(), 1);
    let segs = last_segments(&ev);
    let done: u64 = segs.iter().map(|s| s.downloaded).sum();
    assert!(done > 0 && done < total, "paused at {done}");
    assert!(h.dir.join("data.bin.dmpart").exists());
    // Nothing more arrives after Paused.
    assert!(h.rx.recv_timeout(Duration::from_millis(400)).is_err());

    // Resume from the reported segments, unlimited.
    h.engine.send(EngineCmd::SetSpeedLimit(0));
    let mut d2 = d.clone();
    d2.total = Some(total);
    d2.resumable = true;
    d2.segments = segs.clone();
    let before = h.cfg.requests.load(Ordering::SeqCst);
    h.engine.send(EngineCmd::Start(d2));
    let ev = h.wait_status(|s| is_completed(s) || matches!(s, Status::Failed(_)), Duration::from_secs(30));
    no_failure(&ev);
    let (_, _, resumable, resumed_segs) = meta(&ev);
    assert!(resumable);
    assert_eq!(resumed_segs, segs, "resumed from saved segment state");
    assert!(h.cfg.requests.load(Ordering::SeqCst) > before);
    assert!(std::fs::read(h.dir.join("data.bin")).unwrap() == *h.cfg.data);
}

#[test]
fn speed_limit_is_enforced() {
    let h = harness("limit", ServerCfg::new(MB + MB / 2));
    h.engine.send(EngineCmd::SetSpeedLimit(512)); // 512 KiB/s -> ~3 s
    let start = Instant::now();
    h.engine.send(EngineCmd::Start(h.download(7, 4)));
    let ev = h.wait_status(|s| is_completed(s) || matches!(s, Status::Failed(_)), Duration::from_secs(30));
    no_failure(&ev);
    let el = start.elapsed();
    assert!(el >= Duration::from_millis(2300), "too fast for the limit: {el:?}");
    assert!(el <= Duration::from_secs(10), "too slow: {el:?}");
    assert!(std::fs::read(h.dir.join("data.bin")).unwrap() == *h.cfg.data);
}

#[test]
fn resume_restarts_when_server_ignores_ranges() {
    let h = harness("ignored", ServerCfg::new(2 * MB));
    let total = h.cfg.data.len() as u64;
    // Pretend a previous session wrote half of each segment (garbage content).
    let part = h.dir.join("data.bin.dmpart");
    std::fs::write(&part, vec![0xAAu8; total as usize]).unwrap();
    let mut d: Download = h.download(8, 2);
    d.total = Some(total);
    d.resumable = true;
    d.segments = segment::split_segments(total, 2);
    for s in &mut d.segments {
        s.downloaded = s.len() / 2;
    }
    // Server advertises ranges (HEAD, probe) but answers real range GETs with 200.
    h.cfg.ignore_data_ranges.store(true, Ordering::SeqCst);
    h.engine.send(EngineCmd::Start(d.clone()));
    let ev = h.wait_status(|s| is_completed(s) || matches!(s, Status::Failed(_)), Duration::from_secs(30));
    no_failure(&ev);
    let metas: Vec<bool> = ev
        .iter()
        .filter_map(|e| match e {
            EngineEvent::Meta { resumable, .. } => Some(*resumable),
            _ => None,
        })
        .collect();
    assert_eq!(metas, vec![true, false], "resume attempted, then restarted as a single stream");
    assert!(std::fs::read(h.dir.join("data.bin")).unwrap() == *h.cfg.data);
}

#[test]
fn cancel_deletes_partial_file() {
    let h = harness("cancel", ServerCfg::new(4 * MB));
    h.engine.send(EngineCmd::SetSpeedLimit(512));
    h.engine.send(EngineCmd::Start(h.download(9, 2)));
    std::thread::sleep(Duration::from_millis(600));
    assert!(h.dir.join("data.bin.dmpart").exists());
    h.engine.send(EngineCmd::Cancel(9));
    h.engine.send(EngineCmd::Cancel(12345)); // unknown id: ignored
    h.engine.send(EngineCmd::Pause(12345));
    let deadline = Instant::now() + Duration::from_secs(5);
    while h.dir.join("data.bin.dmpart").exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!h.dir.join("data.bin.dmpart").exists());
    assert!(!h.dir.join("data.bin").exists());
    std::thread::sleep(Duration::from_millis(200));
    while let Ok(ev) = h.rx.try_recv() {
        assert!(!matches!(ev, EngineEvent::Status { status: Status::Paused | Status::Completed | Status::Failed(_), .. }), "{ev:?}");
    }
}

#[test]
fn empty_and_unknown_size() {
    let h = harness("empty", ServerCfg::new(0));
    h.engine.send(EngineCmd::Start(h.download(10, 4)));
    let ev = h.wait_status(|s| is_completed(s) || matches!(s, Status::Failed(_)), Duration::from_secs(10));
    no_failure(&ev);
    assert_eq!(std::fs::metadata(h.dir.join("data.bin")).unwrap().len(), 0);
}
