//! Manager: owns download list + settings, schedules the queue, talks to Engine.
//! PUBLIC SIGNATURES FROZEN; bodies owned by Agent MANAGER. The UI calls only these.
use crate::engine::Engine;
use crate::model::*;
use crate::store;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{mpsc::Receiver, Arc};
use std::time::{Duration, Instant};

/// Progress-only changes are written at most this often.
const AUTOSAVE_INTERVAL: Duration = Duration::from_secs(2);
/// The clipboard is read at most this often.
const CLIPBOARD_INTERVAL: Duration = Duration::from_millis(700);
/// How long we wait for the engine to confirm a pause before allowing a restart anyway.
const PAUSE_CONFIRM_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_FILE_NAME_CHARS: usize = 200;
const MAX_CLIPBOARD_URL_LEN: usize = 4096;

/// Where engine commands go: the real Engine, or (tests) a recorder.
enum EngineLink {
    Real(Engine),
    #[cfg(test)]
    Recorder(std::sync::Arc<std::sync::Mutex<Vec<EngineCmd>>>),
}

impl EngineLink {
    fn send(&self, cmd: EngineCmd) {
        match self {
            EngineLink::Real(engine) => engine.send(cmd),
            #[cfg(test)]
            EngineLink::Recorder(log) => {
                if let Ok(mut log) = log.lock() {
                    log.push(cmd);
                }
            }
        }
    }
}

pub struct Manager {
    pub downloads: Vec<Download>,
    pub settings: Settings,
    engine: EngineLink,
    events: Receiver<EngineEvent>,
    next_id: u64,
    /// Ids whose file name must not be replaced by a server-suggested one any more
    /// (explicit user name, or the first probe already happened). Persisted.
    locked_names: HashSet<DownloadId>,
    /// File name each running transfer was started with (to reconcile after a rename on Meta).
    engine_names: HashMap<DownloadId, String>,
    /// Pause sent, engine has not confirmed yet; such ids are not restarted until it does.
    pausing: HashMap<DownloadId, Instant>,
    dirty: bool,
    save_asap: bool,
    last_save: Instant,
    /// None => the default per-user state file; Some => explicit path (tests).
    save_path: Option<PathBuf>,
    clipboard: Option<arboard::Clipboard>,
    /// Last clipboard text seen; None until the baseline read.
    clip_last: Option<String>,
    clip_checked: Option<Instant>,
}

impl Manager {
    /// Loads persisted state, creates the Engine, restores downloads
    /// (Downloading/Connecting -> Paused), then schedules the queue.
    pub fn new(rt: tokio::runtime::Handle, repaint: Arc<dyn Fn() + Send + Sync>) -> Self {
        let st = store::load();
        let (tx, rx) = std::sync::mpsc::channel();
        let engine = Engine::new(rt, tx, repaint, st.settings.user_agent.clone());
        let mut m = Self::with_parts(EngineLink::Real(engine), rx, st, None);
        m.schedule();
        m
    }

    /// Builds a Manager from already-created parts (lets tests inject events and a temp path).
    fn with_parts(engine: EngineLink, events: Receiver<EngineEvent>, mut st: store::State, save_path: Option<PathBuf>) -> Self {
        normalize_state(&mut st);
        engine.send(EngineCmd::SetSpeedLimit(st.settings.speed_limit_kbps));
        Manager {
            downloads: st.downloads,
            settings: st.settings,
            engine,
            events,
            next_id: st.next_id,
            locked_names: st.locked_names.into_iter().collect(),
            engine_names: HashMap::new(),
            pausing: HashMap::new(),
            dirty: false,
            save_asap: false,
            last_save: Instant::now(),
            save_path,
            clipboard: None,
            clip_last: None,
            clip_checked: None,
        }
    }

    /// Call once per UI frame: drain engine events, update state, start queued items up to
    /// `max_concurrent`, autosave when dirty (throttled). Cheap when idle.
    pub fn poll(&mut self) {
        while let Ok(ev) = self.events.try_recv() {
            self.handle_event(ev);
        }
        if !self.pausing.is_empty() {
            self.pausing.retain(|_, since| since.elapsed() < PAUSE_CONFIRM_TIMEOUT);
        }
        self.schedule();
        if self.dirty && (self.save_asap || self.last_save.elapsed() >= AUTOSAVE_INTERVAL) {
            self.save_now();
        }
    }

    /// Add a URL. `dir`/`file_name` None => settings default / derived from URL (deduped).
    /// Category chosen from extension. Starts automatically if `settings.auto_start`.
    /// Returns None if URL is invalid (not http/https).
    pub fn add(&mut self, url: &str, dir: Option<std::path::PathBuf>, file_name: Option<String>) -> Option<DownloadId> {
        let url = parse_http_url(url)?;
        let save_dir = dir
            .filter(|d| !d.as_os_str().is_empty())
            .unwrap_or_else(|| self.settings.default_dir.clone());
        let explicit = file_name.as_deref().map(sanitize_file_name).filter(|n| !n.is_empty());
        let wanted = match &explicit {
            Some(name) => name.clone(),
            None => derive_file_name(url.as_str()),
        };
        let file_name = self.unique_name(&save_dir, &wanted, None);
        let id = self.next_id.max(1);
        self.next_id = id + 1;
        if explicit.is_some() {
            self.locked_names.insert(id);
        }
        self.downloads.push(Download {
            id,
            url: url.to_string(),
            category: category_for(&file_name),
            file_name,
            save_dir,
            total: None,
            downloaded: 0,
            status: if self.settings.auto_start { Status::Queued } else { Status::Paused },
            connections: self.settings.connections_per_download.clamp(1, 16),
            resumable: false,
            segments: Vec::new(),
            added_at: unix_now(),
            speed_bps: 0,
        });
        self.mark_dirty(true);
        Some(id)
    }

    /// Queued -> Paused (no engine call); active -> EngineCmd::Pause and Paused right away
    /// (the engine's confirmation is awaited before the item may be started again).
    pub fn pause(&mut self, id: DownloadId) {
        let Some(i) = self.index_of(id) else { return };
        match self.downloads[i].status {
            Status::Queued => {}
            Status::Connecting | Status::Downloading => {
                self.engine.send(EngineCmd::Pause(id));
                self.pausing.insert(id, Instant::now());
            }
            _ => return,
        }
        let d = &mut self.downloads[i];
        d.status = Status::Paused;
        d.speed_bps = 0;
        self.mark_dirty(false);
    }

    /// Paused/Failed -> Queued (scheduler starts it).
    pub fn resume(&mut self, id: DownloadId) {
        let Some(i) = self.index_of(id) else { return };
        let d = &mut self.downloads[i];
        if matches!(d.status, Status::Paused | Status::Failed(_)) {
            d.status = Status::Queued;
            d.speed_bps = 0;
            self.mark_dirty(false);
        }
    }

    pub fn pause_all(&mut self) {
        let ids: Vec<DownloadId> = self.downloads.iter().map(|d| d.id).collect();
        for id in ids {
            self.pause(id);
        }
    }

    pub fn resume_all(&mut self) {
        let ids: Vec<DownloadId> = self.downloads.iter().map(|d| d.id).collect();
        for id in ids {
            self.resume(id);
        }
    }

    /// Removes from list. `delete_file` also deletes the completed file / .dmpart.
    pub fn remove(&mut self, id: DownloadId, delete_file: bool) {
        let Some(i) = self.index_of(id) else { return };
        let d = self.downloads.remove(i);
        let active = matches!(d.status, Status::Connecting | Status::Downloading);
        let stopping = self.pausing.remove(&id).is_some();
        let engine_name = self.engine_names.remove(&id);
        self.locked_names.remove(&id);
        if delete_file {
            if d.status == Status::Completed {
                let _ = std::fs::remove_file(d.path());
            } else {
                if active || stopping {
                    // The engine stops the transfer and deletes the partial file itself.
                    self.engine.send(EngineCmd::Cancel(id));
                }
                let _ = std::fs::remove_file(d.part_path());
                if let Some(name) = engine_name.filter(|n| *n != d.file_name) {
                    let _ = std::fs::remove_file(d.save_dir.join(format!("{name}.dmpart")));
                }
            }
        } else if active {
            self.engine.send(EngineCmd::Pause(id));
        }
        self.mark_dirty(true);
    }

    pub fn clear_completed(&mut self) {
        let before = self.downloads.len();
        self.downloads.retain(|d| d.status != Status::Completed);
        if self.downloads.len() != before {
            let ids: HashSet<DownloadId> = self.downloads.iter().map(|d| d.id).collect();
            self.locked_names.retain(|id| ids.contains(id));
            self.engine_names.retain(|id, _| ids.contains(id));
            self.mark_dirty(true);
        }
    }

    /// Applies new settings (pushes speed limit to engine, saves).
    ///
    /// `user_agent` is handed to the Engine only when it is constructed, so a changed value is
    /// stored here but takes effect on the next launch. `connections_per_download` applies to
    /// downloads added afterwards; a raised `max_concurrent` is picked up by the next `poll`.
    pub fn apply_settings(&mut self, s: Settings) {
        let mut s = s;
        if s.default_dir.as_os_str().is_empty() {
            s.default_dir = self.settings.default_dir.clone();
        }
        clamp_settings(&mut s);
        if !s.watch_clipboard {
            // Re-enabling later starts from a fresh baseline instead of firing on stale text.
            self.clip_last = None;
        }
        self.settings = s;
        self.engine.send(EngineCmd::SetSpeedLimit(self.settings.speed_limit_kbps));
        self.save_now();
    }

    /// If `settings.watch_clipboard` and the clipboard text changed to a new http(s) URL,
    /// returns it (once). UI shows the Add dialog prefilled.
    pub fn take_clipboard_url(&mut self) -> Option<String> {
        if !self.settings.watch_clipboard {
            self.clip_last = None;
            return None;
        }
        let now = Instant::now();
        if self.clip_checked.is_some_and(|t| now.duration_since(t) < CLIPBOARD_INTERVAL) {
            return None;
        }
        self.clip_checked = Some(now);
        if self.clipboard.is_none() {
            self.clipboard = arboard::Clipboard::new().ok();
        }
        // Non-text clipboard content (or a transient error) counts as "no text".
        let text = self.clipboard.as_mut()?.get_text().unwrap_or_default();
        self.observe_clipboard_text(text)
    }

    /// Clipboard decision logic, separated from the OS clipboard so it can be unit-tested.
    fn observe_clipboard_text(&mut self, text: String) -> Option<String> {
        let Some(last) = self.clip_last.as_ref() else {
            // First read after startup (or after enabling the watcher): baseline only.
            self.clip_last = Some(text);
            return None;
        };
        if *last == text {
            return None;
        }
        let candidate = text.trim().to_string();
        self.clip_last = Some(text);
        if candidate.is_empty() || candidate.len() > MAX_CLIPBOARD_URL_LEN || candidate.chars().any(char::is_whitespace) {
            return None;
        }
        let parsed = parse_http_url(&candidate)?;
        let already_listed = self
            .downloads
            .iter()
            .any(|d| d.status != Status::Completed && (d.url == candidate || d.url == parsed.as_str()));
        if already_listed {
            return None;
        }
        Some(candidate)
    }

    /// Sum of speed of active downloads (bytes/sec).
    pub fn total_speed(&self) -> u64 {
        self.downloads.iter().map(|d| d.speed_bps).sum()
    }

    /// Flush state to disk (call on exit).
    pub fn save_now(&mut self) {
        let mut locked: Vec<u64> = self.locked_names.iter().copied().collect();
        locked.sort_unstable();
        let state = store::State {
            downloads: self.downloads.clone(),
            settings: self.settings.clone(),
            next_id: self.next_id,
            locked_names: locked,
        };
        match &self.save_path {
            None => store::save(&state),
            Some(path) => {
                if let Err(e) = store::save_to(path, &state) {
                    tracing::warn!("failed to save state to {}: {e}", path.display());
                }
            }
        }
        self.dirty = false;
        self.save_asap = false;
        self.last_save = Instant::now();
    }

    // ---- private -------------------------------------------------------------------------

    fn index_of(&self, id: DownloadId) -> Option<usize> {
        self.downloads.iter().position(|d| d.id == id)
    }

    fn mark_dirty(&mut self, asap: bool) {
        self.dirty = true;
        self.save_asap |= asap;
    }

    /// Starts Queued downloads in list order while fewer than `max_concurrent` are active.
    fn schedule(&mut self) {
        let max = self.settings.max_concurrent.clamp(1, 10);
        let mut active = self
            .downloads
            .iter()
            .filter(|d| matches!(d.status, Status::Connecting | Status::Downloading))
            .count();
        if active >= max {
            return;
        }
        for i in 0..self.downloads.len() {
            if active >= max {
                break;
            }
            let d = &mut self.downloads[i];
            if d.status != Status::Queued || self.pausing.contains_key(&d.id) {
                continue;
            }
            // Mark as Connecting right away so the next poll does not start it twice.
            d.status = Status::Connecting;
            d.speed_bps = 0;
            let cmd = d.clone();
            self.engine_names.insert(cmd.id, cmd.file_name.clone());
            self.engine.send(EngineCmd::Start(cmd));
            self.dirty = true;
            active += 1;
        }
    }

    fn handle_event(&mut self, ev: EngineEvent) {
        match ev {
            EngineEvent::Meta { id, total, file_name, resumable, segments } => {
                let Some(i) = self.index_of(id) else { return };
                // Only the first probe may rename, and never an explicitly named download.
                if self.locked_names.insert(id) {
                    let suggested = file_name.as_deref().map(sanitize_server_name).filter(|n| !n.is_empty());
                    if let Some(name) = suggested {
                        if name != self.downloads[i].file_name {
                            let dir = self.downloads[i].save_dir.clone();
                            let unique = self.unique_name(&dir, &name, Some(id));
                            let d = &mut self.downloads[i];
                            d.category = category_for(&unique);
                            d.file_name = unique;
                        }
                    }
                }
                let d = &mut self.downloads[i];
                if total.is_some() {
                    d.total = total;
                }
                d.resumable = resumable;
                d.downloaded = segments.iter().map(|s| s.downloaded).sum();
                d.segments = segments;
                self.mark_dirty(false);
            }
            EngineEvent::Progress { id, segments, speed_bps } => {
                let Some(i) = self.index_of(id) else { return };
                let d = &mut self.downloads[i];
                if d.status == Status::Completed {
                    return;
                }
                d.downloaded = segments.iter().map(|s| s.downloaded).sum();
                d.segments = segments;
                let active = matches!(d.status, Status::Connecting | Status::Downloading);
                d.speed_bps = if active { speed_bps } else { 0 };
                self.mark_dirty(false);
            }
            EngineEvent::Status { id, status } => {
                let Some(i) = self.index_of(id) else { return };
                let current = self.downloads[i].status.clone();
                match status {
                    Status::Connecting | Status::Downloading => {
                        // Ignore stale "running" reports for items the user already paused.
                        if matches!(current, Status::Connecting | Status::Downloading) && current != status {
                            self.downloads[i].status = status;
                            self.mark_dirty(false);
                        }
                    }
                    Status::Paused | Status::Failed(_) => {
                        self.pausing.remove(&id);
                        self.reconcile_files(i, false);
                        // Queued here means the user resumed while the engine was still
                        // stopping: keep it queued so the scheduler restarts it.
                        if matches!(current, Status::Queued | Status::Completed) {
                            return;
                        }
                        let failed = matches!(status, Status::Failed(_));
                        let d = &mut self.downloads[i];
                        d.status = status;
                        d.speed_bps = 0;
                        self.mark_dirty(failed);
                    }
                    Status::Completed => {
                        self.pausing.remove(&id);
                        self.reconcile_files(i, true);
                        let d = &mut self.downloads[i];
                        d.status = Status::Completed;
                        d.speed_bps = 0;
                        match d.total {
                            Some(t) => d.downloaded = t,
                            None => {
                                let size = std::fs::metadata(d.path()).map(|m| m.len()).unwrap_or(d.downloaded);
                                d.total = Some(size);
                                d.downloaded = size;
                            }
                        }
                        for s in &mut d.segments {
                            if s.end >= s.start {
                                s.downloaded = s.len();
                            }
                        }
                        self.mark_dirty(true);
                    }
                    Status::Queued => {}
                }
            }
        }
    }

    /// A transfer is started under the name known at that time; if a Meta event renamed the
    /// entry meanwhile and the engine kept writing under the old name, move the file (or the
    /// partial file) to the new name once the transfer has stopped. If that is impossible the
    /// entry falls back to the name that is really on disk.
    fn reconcile_files(&mut self, i: usize, completed: bool) {
        let d = &self.downloads[i];
        let Some(old) = self.engine_names.remove(&d.id) else { return };
        if old == d.file_name {
            return;
        }
        let (from, to) = if completed {
            (d.save_dir.join(&old), d.path())
        } else {
            (d.save_dir.join(format!("{old}.dmpart")), d.part_path())
        };
        if !from.exists() {
            return; // the engine already uses the new name (or there is nothing to move)
        }
        if to.exists() || std::fs::rename(&from, &to).is_err() {
            let d = &mut self.downloads[i];
            d.category = category_for(&old);
            d.file_name = old;
        }
    }

    /// `name`, or "name (n).ext", such that it collides neither with a file (or partial file)
    /// in `dir` nor with another list entry saved to the same directory.
    fn unique_name(&self, dir: &Path, name: &str, exclude: Option<DownloadId>) -> String {
        // Names on disk, lowercased, so collisions are case-insensitive on every file system.
        let on_disk: std::collections::HashSet<String> = std::fs::read_dir(dir)
            .map(|rd| rd.flatten().map(|e| e.file_name().to_string_lossy().to_lowercase()).collect())
            .unwrap_or_default();
        dedupe_name(name, |candidate| {
            let lower = candidate.to_lowercase();
            self.downloads
                .iter()
                .any(|d| Some(d.id) != exclude && d.save_dir == dir && d.file_name.to_lowercase() == lower)
                || on_disk.contains(&lower)
                || on_disk.contains(&format!("{lower}.dmpart"))
        })
    }
}

/// Crash recovery + sanity fixes for freshly loaded state.
fn normalize_state(st: &mut store::State) {
    clamp_settings(&mut st.settings);
    for d in &mut st.downloads {
        d.speed_bps = 0;
        if matches!(d.status, Status::Connecting | Status::Downloading) {
            // Segments are kept, so the engine resumes where it stopped.
            d.status = Status::Paused;
        }
        d.connections = d.connections.clamp(1, 16);
    }
    let max_id = st.downloads.iter().map(|d| d.id).max().unwrap_or(0);
    st.next_id = st.next_id.max(max_id.saturating_add(1)).max(1);
    let ids: HashSet<DownloadId> = st.downloads.iter().map(|d| d.id).collect();
    st.locked_names.retain(|id| ids.contains(id));
}

fn clamp_settings(s: &mut Settings) {
    s.max_concurrent = s.max_concurrent.clamp(1, 10);
    s.connections_per_download = s.connections_per_download.clamp(1, 16);
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Trimmed, absolute http/https URL with a host; anything else is rejected.
fn parse_http_url(input: &str) -> Option<url::Url> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    let http = matches!(parsed.scheme(), "http" | "https");
    (http && parsed.host_str().is_some_and(|h| !h.is_empty())).then_some(parsed)
}

/// Makes `name` a legal Windows file name: illegal and control characters become '_',
/// leading whitespace and trailing dots/spaces are dropped, reserved device names get a '_'
/// prefix, overlong names are shortened (keeping the extension). May return an empty string.
fn sanitize_file_name(name: &str) -> String {
    let replaced: String = name
        .chars()
        .map(|c| if c.is_control() || r#"<>:"/\|?*"#.contains(c) { '_' } else { c })
        .collect();
    let mut out = replaced.trim_start().trim_end_matches(['.', ' ']).to_string();
    if out.is_empty() {
        return out;
    }
    let device = out.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    let numbered = device.len() == 4
        && (device.starts_with("COM") || device.starts_with("LPT"))
        && device.ends_with(|c: char| c.is_ascii_digit());
    if matches!(device.as_str(), "CON" | "PRN" | "AUX" | "NUL") || numbered {
        out.insert(0, '_');
    }
    if out.chars().count() > MAX_FILE_NAME_CHARS {
        let (stem, ext) = split_name(&out);
        let keep = MAX_FILE_NAME_CHARS.saturating_sub(ext.chars().count());
        let stem: String = stem.chars().take(keep).collect();
        out = format!("{}{ext}", stem.trim_end_matches(['.', ' ']));
    }
    out
}

/// A server-suggested name may carry a path; only its last component is used.
fn sanitize_server_name(name: &str) -> String {
    sanitize_file_name(name.rsplit(['/', '\\']).next().unwrap_or(name))
}

/// Splits into (stem, extension incl. dot). Extensions are short and alphanumeric; a
/// preceding ".tar" belongs to the extension ("a.tar.gz" -> ("a", ".tar.gz")).
fn split_name(name: &str) -> (&str, &str) {
    let Some(dot) = name.rfind('.') else { return (name, "") };
    let ext = &name[dot + 1..];
    if dot == 0 || ext.is_empty() || ext.len() > 10 || !ext.chars().all(|c| c.is_ascii_alphanumeric()) {
        return (name, "");
    }
    let stem = &name[..dot];
    if stem.len() > 4 && stem.is_char_boundary(stem.len() - 4) && stem[stem.len() - 4..].eq_ignore_ascii_case(".tar") {
        return (&name[..dot - 4], &name[dot - 4..]);
    }
    (stem, &name[dot..])
}

/// Returns `name` if free, else the first free "stem (n).ext".
fn dedupe_name(name: &str, taken: impl Fn(&str) -> bool) -> String {
    if !taken(name) {
        return name.to_string();
    }
    let (stem, ext) = split_name(name);
    (1u32..)
        .map(|n| format!("{stem} ({n}){ext}"))
        .find(|candidate| !taken(candidate))
        .unwrap_or_else(|| name.to_string())
}

/// Pure helpers the MANAGER agent implements + unit-tests (used by `add`).
///
/// File name for a URL: last non-empty path segment, percent-decoded (the query and fragment
/// are not part of it), made safe for Windows. Falls back to the host name, then "download".
pub fn derive_file_name(url: &str) -> String {
    let Ok(parsed) = url::Url::parse(url.trim()) else { return "download".into() };
    if let Some(segments) = parsed.path_segments() {
        for segment in segments.rev() {
            let decoded = percent_encoding::percent_decode_str(segment).decode_utf8_lossy();
            let name = sanitize_file_name(&decoded);
            if !name.is_empty() {
                return name;
            }
        }
    }
    let host = sanitize_file_name(parsed.host_str().unwrap_or(""));
    if host.is_empty() {
        "download".into()
    } else {
        host
    }
}

pub fn category_for(file_name: &str) -> Category {
    let ext = match file_name.rfind('.') {
        Some(dot) => file_name[dot + 1..].to_ascii_lowercase(),
        None => return Category::General,
    };
    match ext.as_str() {
        "zip" | "rar" | "7z" | "tar" | "gz" | "bz2" | "xz" | "zst" | "tgz" => Category::Compressed,
        "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "txt" | "rtf" | "odt" | "epub" | "csv" | "md" => {
            Category::Documents
        }
        "mp3" | "flac" | "wav" | "aac" | "ogg" | "m4a" | "wma" | "opus" => Category::Music,
        "mp4" | "mkv" | "avi" | "mov" | "wmv" | "webm" | "flv" | "m4v" | "ts" => Category::Video,
        "exe" | "msi" | "dmg" | "deb" | "rpm" | "apk" | "appimage" | "iso" | "bat" | "sh" => Category::Programs,
        "jpg" | "jpeg" | "png" | "gif" | "bmp" | "webp" | "svg" | "ico" | "tiff" | "heic" => Category::Images,
        _ => Category::General,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::Sender;

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("dm-mgr-{}-{tag}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    struct Fixture {
        m: Manager,
        tx: Sender<EngineEvent>,
        dir: PathBuf,
        /// Every command the Manager sent to the (fake) engine.
        cmds: Arc<std::sync::Mutex<Vec<EngineCmd>>>,
    }

    impl Fixture {
        fn take_cmds(&self) -> Vec<EngineCmd> {
            std::mem::take(&mut *self.cmds.lock().unwrap())
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn fixture_with(tag: &str, mut st: store::State) -> Fixture {
        let dir = temp_dir(tag);
        st.settings.default_dir = dir.join("downloads");
        std::fs::create_dir_all(&st.settings.default_dir).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let cmds = Arc::new(std::sync::Mutex::new(Vec::new()));
        let m = Manager::with_parts(EngineLink::Recorder(cmds.clone()), rx, st, Some(dir.join("state.json")));
        Fixture { m, tx, dir, cmds }
    }

    fn fixture(tag: &str, max_concurrent: usize) -> Fixture {
        let mut st = store::State::default();
        st.settings.max_concurrent = max_concurrent;
        st.settings.auto_start = true;
        fixture_with(tag, st)
    }

    fn url(n: u32) -> String {
        format!("http://127.0.0.1:9/files/file{n}.bin")
    }

    fn statuses(m: &Manager) -> Vec<Status> {
        m.downloads.iter().map(|d| d.status.clone()).collect()
    }

    fn download(id: u64, status: Status) -> Download {
        Download {
            id,
            url: format!("http://127.0.0.1:9/f{id}.zip"),
            file_name: format!("f{id}.zip"),
            save_dir: PathBuf::from("."),
            total: Some(100),
            downloaded: 40,
            status,
            category: Category::Compressed,
            connections: 4,
            resumable: true,
            segments: vec![Segment { start: 0, end: 99, downloaded: 40 }],
            added_at: 0,
            speed_bps: 999,
        }
    }

    // ---- pure helpers --------------------------------------------------------------------

    #[test]
    fn derive_basic_and_query() {
        assert_eq!(derive_file_name("https://example.com/files/archive.tar.gz?token=1&x=/y.exe#frag"), "archive.tar.gz");
        assert_eq!(derive_file_name("  http://example.com/a/b/setup.exe  "), "setup.exe");
        assert_eq!(derive_file_name("https://example.com/My%20File%20%281%29.pdf"), "My File (1).pdf");
        assert_eq!(derive_file_name("https://example.com/%D1%84%D0%B0%D0%B9%D0%BB.zip"), "файл.zip");
    }

    #[test]
    fn derive_fallbacks() {
        assert_eq!(derive_file_name("https://example.com"), "example.com");
        assert_eq!(derive_file_name("https://example.com/"), "example.com");
        assert_eq!(derive_file_name("https://example.com/?file=x.zip"), "example.com");
        assert_eq!(derive_file_name("https://example.com/dir/"), "dir");
        assert_eq!(derive_file_name("https://example.com/%20/"), "example.com");
        assert_eq!(derive_file_name("not a url"), "download");
        assert_eq!(derive_file_name(""), "download");
    }

    #[test]
    fn derive_sanitizes() {
        assert_eq!(derive_file_name("https://example.com/a%2Fb%3Ac%3F.txt"), "a_b_c_.txt");
        assert_eq!(derive_file_name("https://example.com/x%5Cy%7Cz%2A%22%3C%3E.bin"), "x_y_z____.bin");
        assert_eq!(derive_file_name("https://example.com/name.%20.%20"), "name");
        assert_eq!(derive_file_name("https://example.com/report.pdf..."), "report.pdf");
        assert_eq!(derive_file_name("https://example.com/a%0Ab.txt"), "a_b.txt");
    }

    #[test]
    fn derive_avoids_reserved_names() {
        assert_eq!(derive_file_name("https://example.com/con"), "_con");
        assert_eq!(derive_file_name("https://example.com/NUL.txt"), "_NUL.txt");
        assert_eq!(derive_file_name("https://example.com/com1.tar.gz"), "_com1.tar.gz");
        assert_eq!(derive_file_name("https://example.com/LPT9"), "_LPT9");
        assert_eq!(derive_file_name("https://example.com/console.log"), "console.log");
        assert_eq!(derive_file_name("https://example.com/com10.txt"), "com10.txt");
    }

    #[test]
    fn derive_limits_length() {
        let long = "a".repeat(400);
        let name = derive_file_name(&format!("https://example.com/{long}.tar.gz"));
        assert_eq!(name.chars().count(), MAX_FILE_NAME_CHARS);
        assert!(name.ends_with(".tar.gz"));
    }

    #[test]
    fn split_name_cases() {
        assert_eq!(split_name("a.zip"), ("a", ".zip"));
        assert_eq!(split_name("a.tar.gz"), ("a", ".tar.gz"));
        assert_eq!(split_name("A.TAR.BZ2"), ("A", ".TAR.BZ2"));
        assert_eq!(split_name("a.b.c.txt"), ("a.b.c", ".txt"));
        assert_eq!(split_name("noext"), ("noext", ""));
        assert_eq!(split_name(".gitignore"), (".gitignore", ""));
        assert_eq!(split_name("Mr. Smith report"), ("Mr. Smith report", ""));
        assert_eq!(split_name(".tar.gz"), (".tar", ".gz"));
    }

    #[test]
    fn dedupe_name_cases() {
        let taken = |names: &'static [&'static str]| move |c: &str| names.contains(&c);
        assert_eq!(dedupe_name("a.zip", taken(&[])), "a.zip");
        assert_eq!(dedupe_name("a.zip", taken(&["a.zip"])), "a (1).zip");
        assert_eq!(dedupe_name("a.zip", taken(&["a.zip", "a (1).zip", "a (2).zip"])), "a (3).zip");
        assert_eq!(dedupe_name("a.tar.gz", taken(&["a.tar.gz"])), "a (1).tar.gz");
        assert_eq!(dedupe_name("README", taken(&["README"])), "README (1)");
        assert_eq!(dedupe_name("v1.2.3.exe", taken(&["v1.2.3.exe"])), "v1.2.3 (1).exe");
    }

    #[test]
    fn category_mapping() {
        use Category::*;
        let cases: &[(&str, Category)] = &[
            ("a.zip", Compressed), ("a.RAR", Compressed), ("a.7z", Compressed), ("a.tar.gz", Compressed),
            ("a.tgz", Compressed), ("a.tar", Compressed), ("a.bz2", Compressed), ("a.xz", Compressed), ("a.zst", Compressed),
            ("a.pdf", Documents), ("a.DOCX", Documents), ("a.xlsx", Documents), ("a.pptx", Documents), ("a.txt", Documents),
            ("a.epub", Documents), ("a.csv", Documents), ("a.md", Documents), ("a.rtf", Documents), ("a.odt", Documents),
            ("a.mp3", Music), ("a.FLAC", Music), ("a.wav", Music), ("a.m4a", Music), ("a.opus", Music), ("a.wma", Music),
            ("a.mp4", Video), ("a.MKV", Video), ("a.webm", Video), ("a.ts", Video), ("a.m4v", Video), ("a.flv", Video),
            ("a.exe", Programs), ("a.msi", Programs), ("a.iso", Programs), ("a.AppImage", Programs), ("a.sh", Programs),
            ("a.apk", Programs), ("a.deb", Programs), ("a.bat", Programs), ("a.dmg", Programs), ("a.rpm", Programs),
            ("a.jpg", Images), ("a.JPEG", Images), ("a.png", Images), ("a.svg", Images), ("a.heic", Images), ("a.ico", Images),
            ("a.bin", General), ("noext", General), ("zip", General), ("a.", General), ("", General),
        ];
        for (name, expected) in cases {
            assert_eq!(category_for(name), *expected, "{name}");
        }
    }

    // ---- state normalization ---------------------------------------------------------------

    #[test]
    fn normalization_on_load() {
        let mut st = store::State::default();
        st.downloads = vec![
            download(3, Status::Downloading),
            download(7, Status::Connecting),
            download(2, Status::Queued),
            download(5, Status::Completed),
            download(4, Status::Failed("x".into())),
            download(1, Status::Paused),
        ];
        st.next_id = 2;
        st.locked_names = vec![3, 99];
        st.settings.max_concurrent = 500;
        st.settings.connections_per_download = 0;
        normalize_state(&mut st);
        let got: Vec<Status> = st.downloads.iter().map(|d| d.status.clone()).collect();
        assert_eq!(
            got,
            vec![Status::Paused, Status::Paused, Status::Queued, Status::Completed, Status::Failed("x".into()), Status::Paused]
        );
        assert!(st.downloads.iter().all(|d| d.speed_bps == 0));
        assert_eq!(st.downloads[0].segments.len(), 1, "segments kept for resume");
        assert_eq!(st.downloads[0].downloaded, 40);
        assert_eq!(st.next_id, 8);
        assert_eq!(st.locked_names, vec![3]);
        assert_eq!(st.settings.max_concurrent, 10);
        assert_eq!(st.settings.connections_per_download, 1);

        let mut empty = store::State::default();
        normalize_state(&mut empty);
        assert_eq!(empty.next_id, 1);
    }

    #[test]
    fn loaded_state_is_normalized_and_ids_continue() {
        let mut st = store::State::default();
        st.downloads = vec![download(41, Status::Downloading)];
        st.settings.auto_start = false;
        let mut f = fixture_with("loaded", st);
        assert_eq!(statuses(&f.m), vec![Status::Paused]);
        f.m.poll();
        assert_eq!(statuses(&f.m), vec![Status::Paused], "restored downloads are not auto-started");
        assert_eq!(f.m.add(&url(1), None, None), Some(42));
    }

    // ---- add -------------------------------------------------------------------------------

    #[test]
    fn add_validates_and_fills_fields() {
        let mut f = fixture("add", 3);
        assert_eq!(f.m.add("ftp://example.com/a.zip", None, None), None);
        assert_eq!(f.m.add("file:///C:/a.zip", None, None), None);
        assert_eq!(f.m.add("example.com/a.zip", None, None), None);
        assert_eq!(f.m.add("   ", None, None), None);
        assert!(f.m.downloads.is_empty());

        f.m.settings.connections_per_download = 6;
        let id = f.m.add("  https://example.com/music/Song%20One.MP3?sig=abc \n", None, None).unwrap();
        let d = &f.m.downloads[0];
        assert_eq!(d.id, id);
        assert_eq!(d.url, "https://example.com/music/Song%20One.MP3?sig=abc");
        assert_eq!(d.file_name, "Song One.MP3");
        assert_eq!(d.category, Category::Music);
        assert_eq!(d.save_dir, f.m.settings.default_dir);
        assert_eq!(d.connections, 6);
        assert_eq!(d.status, Status::Queued);
        assert!(d.added_at > 1_600_000_000);

        f.m.settings.auto_start = false;
        let other = f.dir.join("elsewhere");
        let id2 = f.m.add(&url(2), Some(other.clone()), Some("my:name?.iso".into())).unwrap();
        assert!(id2 > id);
        let d = &f.m.downloads[1];
        assert_eq!(d.status, Status::Paused);
        assert_eq!(d.save_dir, other);
        assert_eq!(d.file_name, "my_name_.iso");
        assert_eq!(d.category, Category::Programs);
    }

    #[test]
    fn add_dedupes_against_list_and_disk() {
        let mut f = fixture("dedupe", 1);
        let dir = f.m.settings.default_dir.clone();
        std::fs::write(dir.join("data.tar.gz"), b"x").unwrap();
        std::fs::write(dir.join("data (1).tar.gz.dmpart"), b"x").unwrap();
        let u = "http://127.0.0.1:9/data.tar.gz";
        f.m.add(u, None, None).unwrap();
        f.m.add(u, None, None).unwrap();
        f.m.add("http://127.0.0.1:9/other/DATA.tar.gz", None, None).unwrap();
        // Same name in a different directory does not collide.
        f.m.add(u, Some(f.dir.join("elsewhere")), None).unwrap();
        // Explicit names are deduped as well.
        f.m.add(&url(1), None, Some("data.tar.gz".into())).unwrap();
        let names: Vec<&str> = f.m.downloads.iter().map(|d| d.file_name.as_str()).collect();
        // List collisions are case-insensitive (Windows file systems), so "DATA (4)" blocks "data (4)".
        assert_eq!(names, ["data (2).tar.gz", "data (3).tar.gz", "DATA (4).tar.gz", "data.tar.gz", "data (5).tar.gz"]);
    }

    // ---- scheduler -------------------------------------------------------------------------

    #[test]
    fn scheduler_respects_max_concurrent() {
        let mut f = fixture("sched", 2);
        let ids: Vec<DownloadId> = (0..5).map(|n| f.m.add(&url(n), None, None).unwrap()).collect();
        assert!(statuses(&f.m).iter().all(|s| *s == Status::Queued));

        f.m.poll();
        use Status::*;
        assert_eq!(statuses(&f.m), vec![Connecting, Connecting, Queued, Queued, Queued]);
        f.m.poll();
        assert_eq!(statuses(&f.m), vec![Connecting, Connecting, Queued, Queued, Queued], "no double start");

        f.tx.send(EngineEvent::Status { id: ids[0], status: Downloading }).unwrap();
        f.m.poll();
        assert_eq!(statuses(&f.m), vec![Downloading, Connecting, Queued, Queued, Queued]);

        // A finished slot goes to the next queued item, in list order.
        f.tx.send(EngineEvent::Status { id: ids[0], status: Completed }).unwrap();
        f.m.poll();
        assert_eq!(statuses(&f.m), vec![Completed, Connecting, Connecting, Queued, Queued]);

        f.tx.send(EngineEvent::Status { id: ids[1], status: Failed("net".into()) }).unwrap();
        f.m.poll();
        assert_eq!(statuses(&f.m), vec![Completed, Failed("net".into()), Connecting, Connecting, Queued]);

        // Raising the limit starts more; lowering it does not stop running ones.
        let mut s = f.m.settings.clone();
        s.max_concurrent = 3;
        f.m.apply_settings(s);
        f.m.poll();
        assert_eq!(statuses(&f.m), vec![Completed, Failed("net".into()), Connecting, Connecting, Connecting]);
        let mut s = f.m.settings.clone();
        s.max_concurrent = 1;
        f.m.apply_settings(s);
        f.m.resume(ids[1]);
        f.m.poll();
        assert_eq!(statuses(&f.m), vec![Completed, Queued, Connecting, Connecting, Connecting]);
    }

    // ---- events ----------------------------------------------------------------------------

    #[test]
    fn meta_progress_and_completion() {
        let mut f = fixture("events", 3);
        let id = f.m.add("http://127.0.0.1:9/get?id=5", None, None).unwrap();
        assert_eq!(f.m.downloads[0].file_name, "get");
        f.m.poll();
        let segs = vec![Segment { start: 0, end: 499, downloaded: 0 }, Segment { start: 500, end: 999, downloaded: 0 }];
        f.tx.send(EngineEvent::Meta {
            id,
            total: Some(1000),
            file_name: Some("..\\evil/Movie: Part 1.MKV".into()),
            resumable: true,
            segments: segs.clone(),
        })
        .unwrap();
        f.tx.send(EngineEvent::Status { id, status: Status::Downloading }).unwrap();
        f.m.poll();
        let d = &f.m.downloads[0];
        assert_eq!(d.file_name, "Movie_ Part 1.MKV");
        assert_eq!(d.category, Category::Video);
        assert_eq!((d.total, d.resumable, d.segments.len()), (Some(1000), true, 2));
        assert_eq!(d.status, Status::Downloading);

        let mut progressed = segs.clone();
        progressed[0].downloaded = 300;
        progressed[1].downloaded = 120;
        f.tx.send(EngineEvent::Progress { id, segments: progressed, speed_bps: 5000 }).unwrap();
        f.m.poll();
        assert_eq!(f.m.downloads[0].downloaded, 420);
        assert_eq!(f.m.downloads[0].speed_bps, 5000);
        assert_eq!(f.m.total_speed(), 5000);

        // A later probe (e.g. after resume) must not rename again.
        f.tx.send(EngineEvent::Meta { id, total: Some(1000), file_name: Some("other.mkv".into()), resumable: true, segments: segs })
            .unwrap();
        f.tx.send(EngineEvent::Status { id, status: Status::Completed }).unwrap();
        // Events for unknown ids are ignored.
        f.tx.send(EngineEvent::Status { id: 9999, status: Status::Completed }).unwrap();
        f.m.poll();
        let d = &f.m.downloads[0];
        assert_eq!(d.file_name, "Movie_ Part 1.MKV");
        assert_eq!(d.status, Status::Completed);
        assert_eq!((d.downloaded, d.speed_bps), (1000, 0));
        assert!(d.segments.iter().all(|s| s.remaining() == 0));
        assert_eq!(f.m.total_speed(), 0);

        // Completion is persisted immediately.
        let saved = store::load_from(&f.dir.join("state.json"));
        assert_eq!(saved.downloads.len(), 1);
        assert_eq!(saved.downloads[0].status, Status::Completed);
        assert_eq!(saved.locked_names, vec![id]);
    }

    #[test]
    fn meta_keeps_explicit_name_and_dedupes_server_name() {
        let mut f = fixture("metaname", 5);
        let explicit = f.m.add(&url(1), None, Some("mine.dat".into())).unwrap();
        let first = f.m.add("http://127.0.0.1:9/dl?id=1", None, None).unwrap();
        let second = f.m.add("http://127.0.0.1:9/dl?id=2", None, None).unwrap();
        f.m.poll();
        for id in [explicit, first, second] {
            f.tx.send(EngineEvent::Meta { id, total: None, file_name: Some("pack.zip".into()), resumable: false, segments: vec![] })
                .unwrap();
        }
        f.m.poll();
        let names: Vec<&str> = f.m.downloads.iter().map(|d| d.file_name.as_str()).collect();
        assert_eq!(names, ["mine.dat", "pack.zip", "pack (1).zip"]);
        assert_eq!(f.m.downloads[0].category, Category::General);
        assert_eq!(f.m.downloads[2].category, Category::Compressed);
    }

    #[test]
    fn renamed_download_is_reconciled_with_engine_file() {
        let mut f = fixture("reconcile", 3);
        let dir = f.m.settings.default_dir.clone();
        let id = f.m.add("http://127.0.0.1:9/get", None, None).unwrap();
        f.m.poll();
        f.tx.send(EngineEvent::Meta { id, total: Some(3), file_name: Some("real.zip".into()), resumable: true, segments: vec![] })
            .unwrap();
        f.m.poll();
        assert_eq!(f.m.downloads[0].file_name, "real.zip");
        // Engine finished under the name it was started with.
        std::fs::write(dir.join("get"), b"abc").unwrap();
        f.tx.send(EngineEvent::Status { id, status: Status::Completed }).unwrap();
        f.m.poll();
        assert!(dir.join("real.zip").exists());
        assert!(!dir.join("get").exists());
        assert_eq!(f.m.downloads[0].path(), dir.join("real.zip"));
    }

    // ---- pause / resume / remove -----------------------------------------------------------

    #[test]
    fn pause_and_resume() {
        use Status::*;
        let mut f = fixture("pause", 1);
        let a = f.m.add(&url(1), None, None).unwrap();
        let b = f.m.add(&url(2), None, None).unwrap();
        f.m.poll();
        assert_eq!(statuses(&f.m), vec![Connecting, Queued]);

        f.m.pause(b); // queued: no engine involvement
        f.m.pause(a); // active: paused locally, engine confirmation pending
        f.m.pause(12345);
        assert_eq!(statuses(&f.m), vec![Paused, Paused]);

        // Resumed before the engine confirmed: not restarted yet, and a stale "Downloading"
        // must not flip it back.
        f.m.resume(a);
        f.tx.send(EngineEvent::Status { id: a, status: Downloading }).unwrap();
        f.m.poll();
        assert_eq!(statuses(&f.m), vec![Queued, Paused]);
        f.tx.send(EngineEvent::Status { id: a, status: Paused }).unwrap();
        f.m.poll();
        assert_eq!(statuses(&f.m), vec![Connecting, Paused], "restarted once the engine stopped");

        f.tx.send(EngineEvent::Status { id: a, status: Failed("e".into()) }).unwrap();
        f.m.poll();
        assert_eq!(statuses(&f.m), vec![Failed("e".into()), Paused]);
        f.m.resume_all();
        assert_eq!(statuses(&f.m), vec![Queued, Queued]);
        f.m.poll();
        assert_eq!(statuses(&f.m), vec![Connecting, Queued]);
        f.m.pause_all();
        assert_eq!(statuses(&f.m), vec![Paused, Paused]);
        assert_eq!(f.m.total_speed(), 0);
    }

    #[test]
    fn remove_and_clear_completed() {
        let mut f = fixture("remove", 1);
        let dir = f.m.settings.default_dir.clone();
        let a = f.m.add(&url(1), None, None).unwrap();
        let b = f.m.add(&url(2), None, None).unwrap();
        let c = f.m.add(&url(3), None, None).unwrap();
        let d = f.m.add(&url(4), None, None).unwrap();
        f.m.poll();
        f.tx.send(EngineEvent::Status { id: a, status: Status::Completed }).unwrap();
        f.m.poll();
        std::fs::write(dir.join("file1.bin"), b"done").unwrap();
        std::fs::write(dir.join("file2.bin.dmpart"), b"part").unwrap();
        std::fs::write(dir.join("file3.bin.dmpart"), b"part").unwrap();

        f.m.remove(c, false);
        assert!(dir.join("file3.bin.dmpart").exists(), "kept without delete_file");
        f.m.remove(b, true);
        assert!(!dir.join("file2.bin.dmpart").exists());
        f.m.remove(a, true);
        assert!(!dir.join("file1.bin").exists());
        f.m.remove(777, true);
        assert_eq!(f.m.downloads.iter().map(|x| x.id).collect::<Vec<_>>(), vec![d]);

        f.m.poll();
        f.tx.send(EngineEvent::Status { id: d, status: Status::Completed }).unwrap();
        f.m.poll();
        let e = f.m.add(&url(5), None, None).unwrap();
        f.m.clear_completed();
        assert_eq!(f.m.downloads.iter().map(|x| x.id).collect::<Vec<_>>(), vec![e]);
        assert_eq!(store::load_from(&f.dir.join("state.json")).downloads.len(), 1);
    }

    #[test]
    fn engine_commands_and_bookkeeping() {
        let mut st = store::State::default();
        st.settings.speed_limit_kbps = 128;
        st.settings.max_concurrent = 2;
        let mut f = fixture_with("cmds", st);
        let cmds = f.take_cmds();
        assert!(matches!(cmds.as_slice(), [EngineCmd::SetSpeedLimit(128)]), "{cmds:?}");

        let a = f.m.add(&url(1), None, None).unwrap();
        let b = f.m.add(&url(2), None, None).unwrap();
        assert!(f.take_cmds().is_empty(), "add itself does not start");
        f.m.poll();
        let started: Vec<DownloadId> = f
            .take_cmds()
            .into_iter()
            .filter_map(|c| match c {
                EngineCmd::Start(d) => {
                    assert_eq!(d.status, Status::Connecting);
                    Some(d.id)
                }
                _ => None,
            })
            .collect();
        assert_eq!(started, vec![a, b]);
        f.m.poll();
        assert!(f.take_cmds().is_empty(), "no double start");

        // Pause sends Pause; removing a download that is still stopping cancels it and
        // clears every per-id map.
        f.m.pause(a);
        assert!(matches!(f.take_cmds().as_slice(), [EngineCmd::Pause(x)] if *x == a));
        assert!(f.m.pausing.contains_key(&a));
        f.m.remove(a, true);
        assert!(matches!(f.take_cmds().as_slice(), [EngineCmd::Cancel(x)] if *x == a));
        assert!(!f.m.pausing.contains_key(&a));
        assert!(!f.m.engine_names.contains_key(&a));

        // Removing an active download without deleting files just stops it.
        f.tx.send(EngineEvent::Meta { id: b, total: None, file_name: None, resumable: false, segments: vec![] }).unwrap();
        f.m.poll();
        assert!(f.m.locked_names.contains(&b));
        f.m.remove(b, false);
        assert!(matches!(f.take_cmds().as_slice(), [EngineCmd::Pause(x)] if *x == b));
        assert!(f.m.engine_names.is_empty() && f.m.pausing.is_empty() && f.m.locked_names.is_empty());
        // Late events for removed ids are ignored.
        f.tx.send(EngineEvent::Status { id: b, status: Status::Paused }).unwrap();
        f.m.poll();
        assert!(f.m.downloads.is_empty());

        let mut s = f.m.settings.clone();
        s.speed_limit_kbps = 0;
        f.m.apply_settings(s);
        assert!(matches!(f.take_cmds().as_slice(), [EngineCmd::SetSpeedLimit(0)]));
    }

    #[test]
    fn autosave_is_throttled() {
        let mut f = fixture("autosave", 1);
        let path = f.dir.join("state.json");
        let id = f.m.add(&url(1), None, None).unwrap();
        f.m.poll(); // add => immediate save
        assert_eq!(store::load_from(&path).downloads.len(), 1);
        let seg = vec![Segment { start: 0, end: 99, downloaded: 10 }];
        f.tx.send(EngineEvent::Progress { id, segments: seg, speed_bps: 1 }).unwrap();
        f.m.poll(); // progress only => not saved yet
        assert_eq!(store::load_from(&path).downloads[0].downloaded, 0);
        f.m.last_save = f.m.last_save.checked_sub(AUTOSAVE_INTERVAL).unwrap();
        f.m.poll();
        assert_eq!(store::load_from(&path).downloads[0].downloaded, 10);
    }

    // ---- settings / clipboard --------------------------------------------------------------

    #[test]
    fn apply_settings_clamps_and_saves() {
        let mut f = fixture("settings", 3);
        let keep_dir = f.m.settings.default_dir.clone();
        let mut s = f.m.settings.clone();
        s.max_concurrent = 0;
        s.connections_per_download = 200;
        s.speed_limit_kbps = 256;
        s.default_dir = PathBuf::new();
        f.m.apply_settings(s);
        assert_eq!(f.m.settings.max_concurrent, 1);
        assert_eq!(f.m.settings.connections_per_download, 16);
        assert_eq!(f.m.settings.default_dir, keep_dir);
        let saved = store::load_from(&f.dir.join("state.json"));
        assert_eq!(saved.settings.speed_limit_kbps, 256);
        assert_eq!(saved.settings.connections_per_download, 16);
    }

    #[test]
    fn clipboard_logic() {
        let mut f = fixture("clip", 3);
        let u = "https://example.com/new.zip";
        // Baseline read never fires, even for a URL.
        assert_eq!(f.m.observe_clipboard_text(u.into()), None);
        assert_eq!(f.m.observe_clipboard_text(u.into()), None);
        assert_eq!(f.m.observe_clipboard_text("hello".into()), None);
        assert_eq!(f.m.observe_clipboard_text(format!("  {u}\r\n")), Some(u.to_string()));
        assert_eq!(f.m.observe_clipboard_text(format!("  {u}\r\n")), None, "only once");
        assert_eq!(f.m.observe_clipboard_text("ftp://example.com/a".into()), None);
        assert_eq!(f.m.observe_clipboard_text("https://a.com/1\nhttps://a.com/2".into()), None);
        assert_eq!(f.m.observe_clipboard_text("see https://a.com/1".into()), None);

        // Already in the list and not completed: suppressed, but remembered as seen.
        let id = f.m.add(&url(1), None, None).unwrap();
        assert_eq!(f.m.observe_clipboard_text(url(1)), None);
        f.m.poll();
        f.tx.send(EngineEvent::Status { id, status: Status::Completed }).unwrap();
        f.m.poll();
        assert_eq!(f.m.observe_clipboard_text(url(1)), None, "unchanged text does not fire");
        assert_eq!(f.m.observe_clipboard_text("x".into()), None);
        assert_eq!(f.m.observe_clipboard_text(url(1)), Some(url(1)), "completed entries may be offered again");

        // Disabled watcher: nothing, and re-enabling starts with a new baseline.
        f.m.settings.watch_clipboard = false;
        assert_eq!(f.m.take_clipboard_url(), None);
        assert!(f.m.clip_last.is_none());
    }
}
