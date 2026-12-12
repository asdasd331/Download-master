//! Shared types. FROZEN: do not change without coordinating all modules.
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub type DownloadId = u64;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Status {
    Queued,
    Connecting,
    Downloading,
    Paused,
    Completed,
    Failed(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Category {
    General,
    Compressed,
    Documents,
    Music,
    Video,
    Programs,
    Images,
}

impl Category {
    pub const ALL: [Category; 7] = [
        Category::General,
        Category::Compressed,
        Category::Documents,
        Category::Music,
        Category::Video,
        Category::Programs,
        Category::Images,
    ];
}

/// Byte range [start, end] inclusive; `downloaded` bytes already written from `start`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Segment {
    pub start: u64,
    pub end: u64,
    pub downloaded: u64,
}

impl Segment {
    pub fn len(&self) -> u64 {
        self.end - self.start + 1
    }
    #[cfg(test)]
    pub fn remaining(&self) -> u64 {
        self.len().saturating_sub(self.downloaded)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Download {
    pub id: DownloadId,
    pub url: String,
    pub file_name: String,
    pub save_dir: PathBuf,
    pub total: Option<u64>,
    pub downloaded: u64,
    pub status: Status,
    pub category: Category,
    /// Connections requested for this download (1..=16).
    pub connections: u8,
    /// Server supports Range (known after probe). Non-resumable => single segment, restarts on resume.
    pub resumable: bool,
    pub segments: Vec<Segment>,
    /// Unix seconds.
    pub added_at: i64,
    /// Runtime only (not persisted meaningfully): current speed in bytes/sec.
    #[serde(skip)]
    pub speed_bps: u64,
}

impl Download {
    pub fn path(&self) -> PathBuf {
        self.save_dir.join(&self.file_name)
    }
    pub fn part_path(&self) -> PathBuf {
        self.save_dir.join(format!("{}.dmpart", self.file_name))
    }
    pub fn fraction(&self) -> f32 {
        match self.total {
            Some(t) if t > 0 => (self.downloaded as f32 / t as f32).clamp(0.0, 1.0),
            _ => 0.0,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub default_dir: PathBuf,
    pub max_concurrent: usize,
    pub connections_per_download: u8,
    /// 0 = unlimited. Applies globally across all downloads.
    pub speed_limit_kbps: u64,
    pub auto_start: bool,
    pub watch_clipboard: bool,
    pub retries: u32,
    pub user_agent: String,
    pub dark_mode: bool,
}

/// Picks the default download folder: the OS "Downloads" folder when known, else
/// `<home>/Downloads` (Linux without xdg-user-dirs), else the current directory.
fn pick_download_dir(download: Option<PathBuf>, home: Option<PathBuf>) -> PathBuf {
    download
        .or_else(|| home.map(|h| h.join("Downloads")))
        .unwrap_or_else(|| PathBuf::from("."))
}

impl Default for Settings {
    fn default() -> Self {
        let dirs = directories::UserDirs::new();
        let dir = pick_download_dir(
            dirs.as_ref().and_then(|d| d.download_dir().map(|p| p.to_path_buf())),
            dirs.as_ref().map(|d| d.home_dir().to_path_buf()),
        );
        Self {
            default_dir: dir,
            max_concurrent: 3,
            connections_per_download: 8,
            speed_limit_kbps: 0,
            auto_start: true,
            watch_clipboard: true,
            retries: 5,
            user_agent: "DownloadMaster/0.1".into(),
            dark_mode: true,
        }
    }
}

/// Manager -> Engine.
#[derive(Clone, Debug)]
pub enum EngineCmd {
    /// Start or resume (uses `download.segments` if non-empty and resumable).
    Start(Download),
    /// Stop transfer, keep .dmpart and segment state; engine emits Status(Paused).
    Pause(DownloadId),
    /// Stop transfer; engine deletes .dmpart. No status event needed.
    Cancel(DownloadId),
    /// Global limit in KiB/s, 0 = unlimited.
    SetSpeedLimit(u64),
}

/// Engine -> Manager.
#[derive(Clone, Debug)]
pub enum EngineEvent {
    /// After probe: real size, server-suggested filename (Content-Disposition), range support.
    Meta {
        id: DownloadId,
        total: Option<u64>,
        file_name: Option<String>,
        resumable: bool,
        segments: Vec<Segment>,
    },
    /// Periodic (~4/s). `segments` has the latest per-segment progress.
    Progress {
        id: DownloadId,
        segments: Vec<Segment>,
        speed_bps: u64,
    },
    /// Connecting / Downloading / Paused / Completed / Failed. On Completed the engine has
    /// already renamed .dmpart -> final file name.
    Status { id: DownloadId, status: Status },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn download_dir_prefers_os_folder_then_home_then_cwd() {
        let dl = Some(PathBuf::from("/data/dl"));
        let home = Some(PathBuf::from("/home/u"));
        assert_eq!(pick_download_dir(dl, home.clone()), PathBuf::from("/data/dl"));
        assert_eq!(pick_download_dir(None, home), PathBuf::from("/home/u").join("Downloads"));
        assert_eq!(pick_download_dir(None, None), PathBuf::from("."));
    }
}
