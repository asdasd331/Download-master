//! Download engine. PUBLIC SIGNATURES FROZEN; bodies owned by Agent ENGINE.
//!
//! One tokio task per running download ("job"): probe -> plan segments -> N segment tasks
//! writing positionally into `<name>.dmpart` -> rename. Jobs are controlled through a
//! `watch` channel (Run / Pause / Cancel) kept in a map keyed by download id.
use crate::model::{Download, DownloadId, EngineCmd, EngineEvent, Segment, Status};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{mpsc::Sender, Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::watch;
use tokio::task::JoinSet;

mod http;
mod limiter;
mod segment;
#[cfg(test)]
mod tests;

use http::{NetError, Probe};
use limiter::Limiter;
use segment::{blocking, run_segment, JobCtx, SegError, SegRt, MAX_ATTEMPTS};

pub struct Engine {
    rt: tokio::runtime::Handle,
    shared: Arc<Shared>,
}

/// Tunables (tests shorten them).
#[derive(Clone, Debug)]
pub(crate) struct Config {
    pub retry_base: Duration,
    pub idle_timeout: Duration,
    pub progress_interval: Duration,
    pub use_proxy: bool,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            retry_base: Duration::from_millis(1000),
            idle_timeout: Duration::from_secs(30),
            progress_interval: Duration::from_millis(250),
            use_proxy: true,
        }
    }
}

/// State shared by the engine handle and all jobs.
pub(crate) struct Shared {
    events: Mutex<Sender<EngineEvent>>,
    repaint: Arc<dyn Fn() + Send + Sync>,
    client: Result<reqwest::Client, String>,
    pub(crate) limiter: Limiter,
    jobs: Mutex<HashMap<DownloadId, JobEntry>>,
    pub(crate) cfg: Config,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ctrl {
    Run,
    Pause,
    Cancel,
}

struct JobEntry {
    ctrl: watch::Sender<Ctrl>,
    /// A Start that arrived while this job was stopping; launched once it has stopped.
    pending: Option<Download>,
}

impl Shared {
    fn emit(&self, ev: EngineEvent) {
        {
            let tx = self.events.lock().unwrap_or_else(|e| e.into_inner());
            if tx.send(ev).is_err() {
                return; // receiver gone (app shutting down)
            }
        }
        (self.repaint)();
    }

    fn status(&self, id: DownloadId, status: Status) {
        self.emit(EngineEvent::Status { id, status });
    }

    fn progress(&self, id: DownloadId, segments: Vec<Segment>, speed_bps: u64) {
        self.emit(EngineEvent::Progress { id, segments, speed_bps });
    }

    fn jobs(&self) -> std::sync::MutexGuard<'_, HashMap<DownloadId, JobEntry>> {
        self.jobs.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Engine {
    /// `events` receives EngineEvents; call `repaint()` after each send so the UI wakes up.
    /// `user_agent` is used for all requests.
    pub fn new(
        rt: tokio::runtime::Handle,
        events: Sender<EngineEvent>,
        repaint: Arc<dyn Fn() + Send + Sync>,
        user_agent: String,
    ) -> Self {
        Self::with_config(rt, events, repaint, user_agent, Config::default())
    }

    pub(crate) fn with_config(
        rt: tokio::runtime::Handle,
        events: Sender<EngineEvent>,
        repaint: Arc<dyn Fn() + Send + Sync>,
        user_agent: String,
        cfg: Config,
    ) -> Self {
        let mut builder = reqwest::Client::builder()
            .user_agent(user_agent)
            .no_gzip() // byte ranges must refer to the identity encoding
            .connect_timeout(Duration::from_secs(20))
            .tcp_keepalive(Duration::from_secs(30))
            .redirect(reqwest::redirect::Policy::limited(10));
        if !cfg.use_proxy {
            builder = builder.no_proxy();
        }
        let client = builder.build().map_err(|e| format!("cannot initialise HTTP client: {e}"));
        let shared = Arc::new(Shared {
            events: Mutex::new(events),
            repaint,
            client,
            limiter: Limiter::new(),
            jobs: Mutex::new(HashMap::new()),
            cfg,
        });
        Engine { rt, shared }
    }

    /// Non-blocking. Never panics on unknown ids.
    pub fn send(&self, cmd: EngineCmd) {
        match cmd {
            EngineCmd::Start(d) => {
                let id = d.id;
                let rx = {
                    let mut jobs = self.shared.jobs();
                    if let Some(entry) = jobs.get_mut(&id) {
                        if *entry.ctrl.borrow() != Ctrl::Run {
                            // Still stopping: restart as soon as it has.
                            entry.pending = Some(d);
                        }
                        return; // already running: ignore
                    }
                    let (tx, rx) = watch::channel(Ctrl::Run);
                    jobs.insert(id, JobEntry { ctrl: tx, pending: None });
                    rx
                };
                spawn_job(&self.rt, self.shared.clone(), d, rx);
            }
            EngineCmd::Pause(id) => {
                if let Some(entry) = self.shared.jobs().get_mut(&id) {
                    entry.pending = None;
                    if *entry.ctrl.borrow() == Ctrl::Run {
                        entry.ctrl.send_replace(Ctrl::Pause);
                    }
                }
            }
            EngineCmd::Cancel(id) => {
                if let Some(entry) = self.shared.jobs().get_mut(&id) {
                    entry.pending = None;
                    entry.ctrl.send_replace(Ctrl::Cancel);
                }
            }
            EngineCmd::SetSpeedLimit(kib) => self.shared.limiter.set_limit_kib(kib),
        }
    }
}

/// Runs a job (and any Start queued while it was stopping), then removes its map entry.
fn spawn_job(rt: &tokio::runtime::Handle, shared: Arc<Shared>, d: Download, rx: watch::Receiver<Ctrl>) {
    rt.spawn(async move {
        let id = d.id;
        let (mut d, mut rx) = (d, rx);
        loop {
            let inner = tokio::spawn(run_job(shared.clone(), d, rx));
            if let Err(e) = inner.await {
                tracing::error!("download {id} task crashed: {e}");
                shared.status(id, Status::Failed("internal error in download engine".into()));
            }
            let next = {
                let mut jobs = shared.jobs();
                match jobs.remove(&id) {
                    Some(JobEntry { pending: Some(nd), .. }) => {
                        let (tx, nrx) = watch::channel(Ctrl::Run);
                        jobs.insert(id, JobEntry { ctrl: tx, pending: None });
                        Some((nd, nrx))
                    }
                    _ => None,
                }
            };
            match next {
                Some((nd, nrx)) => {
                    d = nd;
                    rx = nrx;
                }
                None => break,
            }
        }
    });
}

enum Outcome {
    Completed,
    /// Stopped by Pause/Cancel; segments = state to report.
    Stopped(Vec<Segment>),
    Failed(String, Vec<Segment>),
}

async fn run_job(sh: Arc<Shared>, d: Download, mut ctrl: watch::Receiver<Ctrl>) {
    let id = d.id;
    let part = d.part_path();
    let outcome = download(&sh, &d, &mut ctrl).await;
    let cmd = *ctrl.borrow();
    match outcome {
        Outcome::Completed => {}
        Outcome::Stopped(_) | Outcome::Failed(..) if cmd == Ctrl::Cancel => {
            if let Err(e) = blocking(move || remove_if_exists(&part)).await {
                tracing::warn!("could not delete {}: {e}", d.part_path().display());
            }
        }
        Outcome::Stopped(segs) => {
            sh.progress(id, segs, 0);
            sh.status(id, Status::Paused);
        }
        Outcome::Failed(msg, segs) => {
            sh.progress(id, segs, 0);
            sh.status(id, Status::Failed(msg));
        }
    }
}

fn remove_if_exists(p: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(p) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Resolves once Pause/Cancel was requested (or the engine side is gone).
async fn stop_requested(ctrl: &mut watch::Receiver<Ctrl>) {
    let _ = ctrl.wait_for(|c| *c != Ctrl::Run).await;
}

fn is_stopping(ctrl: &watch::Receiver<Ctrl>) -> bool {
    *ctrl.borrow() != Ctrl::Run
}

/// Probe with retries; Err(None) = stopped.
async fn probe_with_retry(
    sh: &Shared,
    client: &reqwest::Client,
    url: &str,
    ctrl: &mut watch::Receiver<Ctrl>,
) -> Result<Probe, Option<String>> {
    let mut attempt = 0u32;
    loop {
        attempt += 1;
        let res = tokio::select! {
            r = http::probe(client, url) => r,
            _ = stop_requested(ctrl) => return Err(None),
        };
        match res {
            Ok(p) => return Ok(p),
            Err(NetError::Permanent(m)) => return Err(Some(m)),
            Err(NetError::Transient(m)) => {
                if attempt >= MAX_ATTEMPTS {
                    return Err(Some(format!("{m} (gave up after {MAX_ATTEMPTS} attempts)")));
                }
                let delay = segment::backoff(sh.cfg.retry_base, attempt, 0);
                tokio::select! {
                    _ = tokio::time::sleep(delay) => {}
                    _ = stop_requested(ctrl) => return Err(None),
                }
            }
        }
    }
}

struct Plan {
    resumable: bool,
    total: Option<u64>,
    segs: Vec<Segment>,
    /// Create/truncate the partial file (otherwise reuse existing data).
    fresh: bool,
}

fn single_plan(total: Option<u64>) -> Plan {
    let segs = match total {
        Some(0) => Vec::new(),
        Some(t) => vec![Segment { start: 0, end: t - 1, downloaded: 0 }],
        None => vec![Segment { start: 0, end: 0, downloaded: 0 }],
    };
    Plan { resumable: false, total, segs, fresh: true }
}

fn make_plan(d: &Download, probe: &Probe, part_len: Option<u64>) -> Plan {
    match probe.total {
        Some(t) if probe.resumable && t > 0 => {
            if segment::segments_valid(&d.segments, t) && part_len == Some(t) && d.segments.iter().any(|s| s.downloaded > 0) {
                Plan { resumable: true, total: Some(t), segs: d.segments.clone(), fresh: false }
            } else {
                Plan { resumable: true, total: Some(t), segs: segment::split_segments(t, d.connections), fresh: true }
            }
        }
        total => single_plan(total),
    }
}

async fn download(sh: &Arc<Shared>, d: &Download, ctrl: &mut watch::Receiver<Ctrl>) -> Outcome {
    let id = d.id;
    sh.status(id, Status::Connecting);
    let client = match &sh.client {
        Ok(c) => c.clone(),
        Err(e) => return Outcome::Failed(e.clone(), d.segments.clone()),
    };
    let probe = match probe_with_retry(sh, &client, &d.url, ctrl).await {
        Ok(p) => p,
        Err(None) => return Outcome::Stopped(d.segments.clone()),
        Err(Some(m)) => return Outcome::Failed(m, d.segments.clone()),
    };
    let part = d.part_path();
    let p2 = part.clone();
    let part_len = blocking(move || Ok(std::fs::metadata(&p2).ok().map(|m| m.len()))).await.ok().flatten();
    let mut plan = make_plan(d, &probe, part_len);

    loop {
        sh.emit(EngineEvent::Meta {
            id,
            total: plan.total,
            file_name: probe.file_name.clone(),
            resumable: plan.resumable,
            segments: plan.segs.clone(),
        });
        if let Err(e) = prepare_file(&part, &plan).await {
            return Outcome::Failed(format!("cannot create file {}: {e}", part.display()), plan.segs.clone());
        }
        let segs = plan
            .segs
            .iter()
            .map(|s| SegRt {
                start: s.start,
                end: if plan.total.is_some() { Some(s.end) } else { None },
                done: (if plan.resumable { s.downloaded } else { 0 }).into(),
            })
            .collect();
        let ctx = Arc::new(JobCtx {
            shared: sh.clone(),
            client: client.clone(),
            url: d.url.clone(),
            part: part.clone(),
            ranged: plan.resumable,
            segs,
            flowing: false.into(),
            first_data: tokio::sync::Notify::new(),
        });
        match transfer(sh, id, &ctx, ctrl).await {
            TransferEnd::Done => return finish(sh, d, &ctx, &part, plan.total).await,
            TransferEnd::Stopped => return Outcome::Stopped(ctx.report()),
            TransferEnd::Failed(m) => return Outcome::Failed(m, ctx.report()),
            TransferEnd::RangeIgnored => {
                tracing::info!("download {id}: server ignored Range, restarting as a single stream");
                plan = single_plan(plan.total);
            }
        }
    }
}

async fn prepare_file(part: &Path, plan: &Plan) -> std::io::Result<()> {
    let part: PathBuf = part.to_path_buf();
    let fresh = plan.fresh;
    let total = plan.total;
    blocking(move || {
        if let Some(dir) = part.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let f = if fresh {
            std::fs::OpenOptions::new().create(true).write(true).truncate(true).open(&part)?
        } else {
            std::fs::OpenOptions::new().create(true).write(true).truncate(false).open(&part)?
        };
        if let Some(t) = total {
            if f.metadata()?.len() != t {
                f.set_len(t)?;
            }
        }
        Ok(())
    })
    .await
}

enum TransferEnd {
    Done,
    Stopped,
    RangeIgnored,
    Failed(String),
}

/// Runs all segment tasks, emitting Downloading/Progress, until done, stopped or failed.
async fn transfer(sh: &Shared, id: DownloadId, ctx: &Arc<JobCtx>, ctrl: &mut watch::Receiver<Ctrl>) -> TransferEnd {
    let (stop_tx, stop_rx) = watch::channel(false);
    let mut set = JoinSet::new();
    let mut spawned = 0usize;
    let mut finished_ok = 0usize;
    for (i, s) in ctx.segs.iter().enumerate() {
        if !s.complete() {
            set.spawn(run_segment(ctx.clone(), i, stop_rx.clone()));
            spawned += 1;
        }
    }
    let mut tick = tokio::time::interval(sh.cfg.progress_interval);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    tick.tick().await; // first tick is immediate
    let mut speed = Speed::new(ctx.total_done());
    let mut announced = false;
    let mut stopping = false;
    let mut error: Option<String> = None;
    let mut range_ignored = false;

    loop {
        tokio::select! {
            r = set.join_next() => match r {
                None => break,
                Some(Ok(Ok(()))) => finished_ok += 1,
                Some(Ok(Err(SegError::Stopped))) => {}
                Some(Ok(Err(SegError::RangeIgnored))) => {
                    range_ignored = true;
                    let _ = stop_tx.send(true);
                }
                Some(Ok(Err(SegError::Failed(m)))) => {
                    error.get_or_insert(m);
                    let _ = stop_tx.send(true);
                }
                Some(Err(e)) => {
                    error.get_or_insert(format!("internal error: {e}"));
                    let _ = stop_tx.send(true);
                }
            },
            _ = tick.tick() => {
                if !announced && ctx.flowing.load(Ordering::Relaxed) {
                    announced = true;
                    sh.status(id, Status::Downloading);
                }
                let total = ctx.total_done();
                let changed = speed.update(total);
                if changed {
                    sh.progress(id, ctx.report(), speed.bps());
                }
            }
            _ = ctx.first_data.notified(), if !announced => {
                announced = true;
                sh.status(id, Status::Downloading);
            }
            _ = stop_requested(ctrl), if !stopping => {
                stopping = true;
                let _ = stop_tx.send(true);
            }
        }
    }
    if !announced && ctx.flowing.load(Ordering::Relaxed) {
        sh.status(id, Status::Downloading);
    }

    if *ctrl.borrow() == Ctrl::Cancel {
        return TransferEnd::Stopped;
    }
    // Every segment task returned Ok (a pause racing with completion still completes).
    if finished_ok == spawned {
        return TransferEnd::Done;
    }
    if is_stopping(ctrl) {
        return TransferEnd::Stopped;
    }
    if let Some(m) = error {
        return TransferEnd::Failed(m);
    }
    if range_ignored {
        return TransferEnd::RangeIgnored;
    }
    TransferEnd::Failed("transfer stopped unexpectedly".into())
}

/// Bytes/sec, exponentially smoothed over ~1 s.
struct Speed {
    last_total: u64,
    last: Instant,
    ema: f64,
}

impl Speed {
    fn new(total: u64) -> Self {
        Speed { last_total: total, last: Instant::now(), ema: 0.0 }
    }

    /// Returns true if bytes arrived or the speed was/is non-zero (worth reporting).
    fn update(&mut self, total: u64) -> bool {
        let now = Instant::now();
        let dt = now.duration_since(self.last).as_secs_f64().max(1e-3);
        let delta = total.saturating_sub(self.last_total);
        let prev = self.bps();
        let inst = delta as f64 / dt;
        let alpha = 1.0 - (-dt).exp(); // time constant 1 s
        self.ema += alpha * (inst - self.ema);
        if self.ema < 1.0 {
            self.ema = 0.0;
        }
        self.last = now;
        self.last_total = total;
        delta > 0 || prev > 0 || self.bps() > 0
    }

    fn bps(&self) -> u64 {
        self.ema.round() as u64
    }
}

/// Verifies size, renames .dmpart -> final name, emits final Progress + Completed.
async fn finish(sh: &Shared, d: &Download, ctx: &JobCtx, part: &Path, total: Option<u64>) -> Outcome {
    let got = ctx.total_done();
    if let Some(t) = total {
        if got != t {
            return Outcome::Failed(format!("size mismatch: expected {t} bytes, got {got}"), ctx.report());
        }
    }
    let part = part.to_path_buf();
    let dest = d.path();
    let res = blocking(move || {
        if total.is_none() {
            // Unknown size: drop any stale tail from an earlier, longer attempt.
            std::fs::OpenOptions::new().write(true).open(&part)?.set_len(got)?;
        }
        if !part.exists() {
            std::fs::OpenOptions::new().create(true).write(true).truncate(false).open(&part)?;
        }
        if std::fs::rename(&part, &dest).is_err() {
            // Windows may refuse to replace e.g. a read-only file; remove and retry once.
            remove_if_exists(&dest)?;
            std::fs::rename(&part, &dest)?;
        }
        Ok(())
    })
    .await;
    if let Err(e) = res {
        return Outcome::Failed(format!("cannot rename to {}: {e}", d.path().display()), ctx.report());
    }
    let mut segs = ctx.report();
    if total.is_none() {
        segs = if got == 0 { Vec::new() } else { vec![Segment { start: 0, end: got - 1, downloaded: got }] };
    }
    sh.progress(d.id, segs, 0);
    sh.status(d.id, Status::Completed);
    Outcome::Completed
}
