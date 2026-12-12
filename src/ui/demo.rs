//! Debug-only demo data (`DM_DEMO=1`): fake rows of every status for visual development.
//!
//! The demo rows replace `mgr.downloads` only while the UI draws; the App swaps the real
//! list back in around every Manager call that polls or persists, so demo rows never reach
//! the engine scheduler or the state file.
use crate::model::{Category, Download, Segment, Status};
use std::path::Path;

const KIB: u64 = 1024;
const MIB: u64 = 1024 * KIB;
const GIB: u64 = 1024 * MIB;
/// Demo ids live far away from real ones.
const BASE_ID: u64 = 9_000_000_000;

pub fn enabled() -> bool {
    std::env::var("DM_DEMO").is_ok_and(|v| v == "1")
}

/// `DM_DEMO_OPEN=add|settings|delete` opens that dialog at startup (screenshots).
pub fn open_at_start() -> Option<String> {
    std::env::var("DM_DEMO_OPEN").ok()
}

pub fn fake_downloads(dir: &Path, now: i64) -> Vec<Download> {
    // (name, total, fraction done, status, category, speed)
    type Row<'a> = (&'a str, Option<u64>, f64, Status, Category, u64);
    let rows: [Row; 12] = [
        ("ubuntu-24.04-desktop-amd64.iso", Some(5 * GIB + 700 * MIB), 0.42, Status::Downloading, Category::Programs, 7 * MIB + 300 * KIB),
        ("Big Buck Bunny 1080p.mkv", Some(690 * MIB), 0.77, Status::Downloading, Category::Video, 2 * MIB + 100 * KIB),
        ("podcast-episode-214.mp3", Some(84 * MIB), 0.05, Status::Connecting, Category::Music, 0),
        ("rust-1.83.0-x86_64-pc-windows-msvc.msi", Some(312 * MIB), 0.31, Status::Paused, Category::Programs, 0),
        ("dataset-2024-full.tar.gz", Some(12 * GIB), 0.0, Status::Queued, Category::Compressed, 0),
        ("annual-report-2023.pdf", Some(3 * MIB + 200 * KIB), 1.0, Status::Completed, Category::Documents, 0),
        ("wallpaper_4k_mountains.jpg", Some(9 * MIB), 1.0, Status::Completed, Category::Images, 0),
        ("setup.exe", None, 0.0, Status::Failed("HTTP 404 Not Found".into()), Category::Programs, 0),
        ("stream-without-length.bin", None, 0.0, Status::Downloading, Category::General, 450 * KIB),
        ("photos-backup.zip", Some(2 * GIB + 300 * MIB), 0.63, Status::Failed("connection reset by peer (5 retries)".into()), Category::Compressed, 0),
        ("lecture-notes, week 3 & 4.docx", Some(780 * KIB), 1.0, Status::Completed, Category::Documents, 0),
        ("very-long-file-name-that-should-be-truncated-nicely-in-the-table-view-2024-final-v2.mp4", Some(1400 * MIB), 0.12, Status::Queued, Category::Video, 0),
    ];
    rows.into_iter()
        .enumerate()
        .map(|(i, (name, total, frac, status, category, speed))| {
            let downloaded = match total {
                Some(t) => (t as f64 * frac) as u64,
                None if status == Status::Downloading => 37 * MIB,
                None => 0,
            };
            Download {
                id: BASE_ID + i as u64,
                url: format!("https://example.com/files/{}", name.replace(' ', "%20")),
                file_name: name.to_owned(),
                save_dir: dir.to_path_buf(),
                total,
                downloaded,
                status,
                category,
                connections: 8,
                resumable: total.is_some(),
                segments: total
                    .map(|t| vec![Segment { start: 0, end: t.saturating_sub(1), downloaded }])
                    .unwrap_or_default(),
                added_at: now - (12 - i as i64) * 5_400,
                speed_bps: speed,
            }
        })
        .collect()
}

/// Advances the simulation by `dt` seconds: active rows make progress and finish,
/// queued rows start while fewer than `max_concurrent` are active.
pub fn tick(downloads: &mut [Download], dt: f32, max_concurrent: usize) {
    let mut active = downloads.iter().filter(|d| matches!(d.status, Status::Connecting | Status::Downloading)).count();
    for d in downloads.iter_mut() {
        match d.status {
            Status::Queued if active < max_concurrent => {
                d.status = Status::Connecting;
                active += 1;
            }
            Status::Connecting => {
                d.total.get_or_insert(64 * MIB);
                d.status = Status::Downloading;
                d.speed_bps = MIB + d.id % 7 * 512 * KIB;
            }
            Status::Downloading => {
                if d.speed_bps == 0 {
                    d.speed_bps = MIB + d.id % 7 * 512 * KIB;
                }
                d.downloaded += (d.speed_bps as f32 * dt) as u64;
                if let Some(t) = d.total {
                    if d.downloaded >= t {
                        d.downloaded = t;
                        d.status = Status::Completed;
                        d.speed_bps = 0;
                    }
                }
            }
            _ => d.speed_bps = 0,
        }
    }
}
