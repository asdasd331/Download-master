//! Persistence. Owned by Agent MANAGER.
//!
//! The whole application state lives in one JSON file in the per-user config directory.
//! Writes are atomic (temp file + rename); loading tolerates a missing, partially invalid or
//! completely corrupt file (the latter is moved aside to `<name>.bak`).
use crate::model::{Download, Settings};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    pub downloads: Vec<Download>,
    pub settings: Settings,
    pub next_id: u64,
    /// Ids whose file name is final (chosen by the user or already confirmed by the server),
    /// so a server-suggested name must not replace it any more.
    pub locked_names: Vec<u64>,
}

const FILE_NAME: &str = "state.json";

/// Location of the state file, in the OS per-user config directory (via the `directories` crate),
/// e.g. `%APPDATA%\DownloadMaster\config\state.json` on Windows.
pub fn default_path() -> PathBuf {
    match directories::ProjectDirs::from("", "", "DownloadMaster") {
        Some(dirs) => dirs.config_dir().join(FILE_NAME),
        None => PathBuf::from("download-master-state.json"),
    }
}

pub fn load() -> State {
    load_from(&default_path())
}

pub fn save(state: &State) {
    let path = default_path();
    if let Err(e) = save_to(&path, state) {
        tracing::warn!("failed to save state to {}: {e}", path.display());
    }
}

/// Never fails: a missing file yields the default state, a corrupt one is renamed to `.bak`.
pub fn load_from(path: &Path) -> State {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) => {
            if e.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!("cannot read {}: {e}", path.display());
            }
            return State::default();
        }
    };
    match parse(&bytes) {
        Some(state) => state,
        None => {
            let bak = with_suffix(path, ".bak");
            let _ = std::fs::remove_file(&bak);
            if let Err(e) = std::fs::rename(path, &bak) {
                tracing::warn!("cannot move corrupt state file aside: {e}");
            } else {
                tracing::warn!("state file was corrupt; moved to {}", bak.display());
            }
            State::default()
        }
    }
}

/// Lenient parse: the document must be a JSON object, but every field is optional and a single
/// bad download entry (or bad settings) does not discard the rest.
fn parse(bytes: &[u8]) -> Option<State> {
    let value: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    let obj = value.as_object()?;
    let mut state = State::default();
    if let Some(s) = obj.get("settings") {
        if let Ok(s) = serde_json::from_value::<Settings>(s.clone()) {
            state.settings = s;
        }
    }
    if let Some(list) = obj.get("downloads").and_then(|v| v.as_array()) {
        state.downloads = list
            .iter()
            .filter_map(|v| serde_json::from_value::<Download>(v.clone()).ok())
            .collect();
    }
    if let Some(n) = obj.get("next_id").and_then(|v| v.as_u64()) {
        state.next_id = n;
    }
    if let Some(list) = obj.get("locked_names").and_then(|v| v.as_array()) {
        state.locked_names = list.iter().filter_map(|v| v.as_u64()).collect();
    }
    Some(state)
}

/// Atomic save: write `<name>.tmp` next to the target, flush, then rename over it.
pub fn save_to(path: &Path, state: &State) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    let json = serde_json::to_vec_pretty(state).map_err(std::io::Error::other)?;
    let tmp = with_suffix(path, ".tmp");
    let written = (|| {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(&json)?;
        f.sync_all()
    })();
    if let Err(e) = written.and_then(|_| std::fs::rename(&tmp, path)) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut s = path.as_os_str().to_os_string();
    s.push(suffix);
    PathBuf::from(s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Category, Segment, Status};

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("dm-store-{}-{tag}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn sample(id: u64, status: Status) -> Download {
        Download {
            id,
            url: format!("https://example.com/file{id}.zip"),
            file_name: format!("file{id}.zip"),
            save_dir: PathBuf::from("C:/dl"),
            total: Some(1000),
            downloaded: 300,
            status,
            category: Category::Compressed,
            connections: 4,
            resumable: true,
            segments: vec![
                Segment { start: 0, end: 499, downloaded: 200 },
                Segment { start: 500, end: 999, downloaded: 100 },
            ],
            added_at: 1_700_000_000,
            speed_bps: 12345,
        }
    }

    #[test]
    fn round_trip() {
        let dir = temp_dir("roundtrip");
        // Parent directories are created on demand.
        let path = dir.join("nested").join("deeper").join("state.json");
        let mut state = State::default();
        state.downloads.push(sample(1, Status::Paused));
        state.downloads.push(sample(2, Status::Failed("boom".into())));
        state.settings.max_concurrent = 7;
        state.settings.speed_limit_kbps = 512;
        state.next_id = 3;
        state.locked_names = vec![2];
        save_to(&path, &state).unwrap();
        assert!(!with_suffix(&path, ".tmp").exists());

        let loaded = load_from(&path);
        assert_eq!(loaded.downloads.len(), 2);
        assert_eq!(loaded.downloads[0].id, 1);
        assert_eq!(loaded.downloads[0].segments, state.downloads[0].segments);
        assert_eq!(loaded.downloads[0].speed_bps, 0, "speed is runtime only");
        assert_eq!(loaded.downloads[1].status, Status::Failed("boom".into()));
        assert_eq!(loaded.settings.max_concurrent, 7);
        assert_eq!(loaded.settings.speed_limit_kbps, 512);
        assert_eq!(loaded.next_id, 3);
        assert_eq!(loaded.locked_names, vec![2]);

        // Saving again replaces the existing file.
        state.next_id = 9;
        save_to(&path, &state).unwrap();
        assert_eq!(load_from(&path).next_id, 9);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_file_gives_default() {
        let dir = temp_dir("missing");
        let state = load_from(&dir.join("state.json"));
        assert!(state.downloads.is_empty());
        assert_eq!(state.next_id, 0);
        assert!(!dir.join("state.json.bak").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_file_is_moved_aside() {
        let dir = temp_dir("corrupt");
        let path = dir.join("state.json");
        std::fs::write(&path, b"{ this is not json").unwrap();
        let state = load_from(&path);
        assert!(state.downloads.is_empty());
        assert!(!path.exists());
        assert_eq!(std::fs::read(dir.join("state.json.bak")).unwrap(), b"{ this is not json");

        // A JSON document of the wrong shape counts as corrupt too.
        std::fs::write(&path, b"[1, 2, 3]").unwrap();
        let _ = load_from(&path);
        assert!(!path.exists());
        assert_eq!(std::fs::read(dir.join("state.json.bak")).unwrap(), b"[1, 2, 3]");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn partial_and_unknown_fields_are_tolerated() {
        let dir = temp_dir("partial");
        let path = dir.join("state.json");
        let good = serde_json::to_value(sample(5, Status::Queued)).unwrap();
        let doc = serde_json::json!({
            "settings": { "max_concurrent": 2, "some_future_field": true },
            "downloads": [ good, { "id": "broken" }, 42 ],
            "unknown": "ignored"
        });
        std::fs::write(&path, serde_json::to_vec(&doc).unwrap()).unwrap();
        let state = load_from(&path);
        assert_eq!(state.downloads.len(), 1);
        assert_eq!(state.downloads[0].id, 5);
        assert_eq!(state.settings.max_concurrent, 2);
        assert_eq!(state.settings.connections_per_download, 8, "missing fields use defaults");
        assert_eq!(state.next_id, 0);
        assert!(path.exists(), "a usable file is not moved aside");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
