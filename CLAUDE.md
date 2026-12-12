# Download Master (Rust) — project notes for the next Claude session

Desktop download manager (IDM / Download Master style). Rust 1.100, Windows 10, egui GUI.
Not a git repo. See `PLAN.md` for the original design and ownership split.

## Status (2026-12-12)
- Feature-complete first version. `cargo test` = 63 passing. `cargo build --release` OK
  -> `target/release/download-master.exe` (~8.7 MB). Smoke-tested: launches and stays up.
- **NOT verified:** a real end-to-end download driven through the GUI against a real server
  (engine is tested only against a local test server in `src/engine/tests.rs`).
  UI agent could not script clicks reliably, so not every click path was exercised.
- **Possible bug:** UI agent saw all table rows vanish once, not reproduced. Investigate if seen.
- Known warnings: `Segment::remaining` unused (`src/model.rs`), unused `anyhow` dep in `Cargo.toml`.
- Leftover build dirs from the swarm, safe to delete: `target-engine/`, `target-manager/`, `target-ui/`.

## Architecture
```
ui (egui) --calls--> Manager --EngineCmd--> Engine (tokio tasks)
   ^                    ^                        |
   +-reads downloads    +------EngineEvent-------+   (std mpsc + repaint callback)
```
| Path | Role |
|---|---|
| `src/model.rs` | Shared types: Download, Segment, Status, Category, Settings, EngineCmd/EngineEvent. Treat as frozen contract; change all consumers together. |
| `src/engine/` | `mod.rs` job control (watch channel Run/Pause/Cancel per download id), `http.rs` probe (HEAD, fallback GET Range 0-0, Content-Disposition), `segment.rs` per-segment download w/ retries, `limiter.rs` global token bucket, `tests.rs` integration tests with local TcpListener server. |
| `src/manager.rs` | Owns `downloads` + `settings`; `poll()` each frame drains events, schedules queue (max_concurrent), throttled autosave (2s), clipboard URL watcher, filename derive/dedupe, `category_for`. Engine is wrapped so tests use a recording fake. |
| `src/store.rs` | JSON state at `%APPDATA%\DownloadMaster\config\state.json`, atomic write, corrupt file -> `.bak`. Also persists `locked_names`. |
| `src/ui/` | `mod.rs` App/toolbar/status bar/shortcuts; `table.rs`, `sidebar.rs`, `add_dialog.rs`, `settings_dialog.rs`, `theme.rs`, `format.rs`, `shell.rs` (open/reveal via ShellExecuteW), `icon.rs`, `demo.rs`. |

## Behaviors worth knowing
- Partial files are `<name>.dmpart` next to the target; renamed on completion.
- Engine renames to the Download's *original* name; Manager's `reconcile_files` moves it to the
  deduped/server-suggested name (engine never sees dedupe results).
- Server 200 instead of 206 on resume => restart as a single stream and emit a second Meta.
- Engine retry count: 5 per segment, resets when an attempt made progress; 4xx (except 408/429) fail fast.
- Unknown size: segments report `end = downloaded - 1`.
- Speed limiter can overshoot briefly at the start of limited downloads.
- Engine disables gzip (`no_gzip`) so byte ranges refer to identity encoding.
- On load, Connecting/Downloading become Paused (segments kept) so the engine resumes.
- Name changes by the server are ignored for ids in `locked_names` (user-chosen names).

## Debug helpers (debug builds only)
- `DM_DEMO=1` fills the table with fake rows (kept apart from the real list/saved state).
- `DM_DEMO_OPEN=add|settings|delete` opens a dialog at startup (for screenshots).

## Commands (PowerShell)
```powershell
cargo test
cargo build --release
$env:DM_DEMO=1; cargo run     # UI with fake data
```

## History / process notes
- Built by a 3-agent swarm (engine, manager+store, UI) with disjoint file ownership.
- User preference (global CLAUDE.md): escalate to the `expert` subagent after two failed fixes,
  on architecture/concurrency/security questions, or when not confident.

## Suggested next steps
1. Real end-to-end GUI test: serve a large file locally (`python -m http.server`) and a real URL;
   try pause/resume, restart mid-download, speed limit, many URLs at once, clipboard capture.
2. Reproduce/fix the "rows vanish" report; click-test context menu, multi-select, delete-with-file.
3. Remove unused `anyhow` and `Segment::remaining` (or use them).
4. Ideas not built: tray icon, scheduler by time, per-download speed limit, checksum verify,
   proxy settings UI, browser integration, installer/packaging.
