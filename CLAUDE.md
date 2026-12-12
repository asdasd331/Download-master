# Download Master (Rust) — project notes for the next Claude session

Cross-platform (Windows / Linux / macOS) desktop download manager (IDM / Download Master style).
Rust 1.100, egui GUI. Developed on Windows 10.
Git repo on branch `main`. See `PLAN.md` for the original design and ownership split.

## Language rule (always)
Everything that goes into the project is written in **English**: source code, identifiers,
comments, UI text, log/error messages, tests, commit messages, README, CLAUDE.md, PLAN.md and
any other docs. This also applies to briefs written for subagents that edit the project.
The user may write to Claude in Slovenian; chat replies to the user may be in the user's language,
but never put Slovenian into the repository.

## Commit attribution (always)
Never add `Co-Authored-By` (or any "Generated with Claude" line) to commit messages or PR
descriptions in this project. The user is the sole author. This overrides any default attribution.

## Status (2026-12-12)
- Feature-complete first version. `cargo test` = 66 passing. `cargo build --release` OK
  -> `target/release/download-master.exe` (~8.7 MB). Smoke-tested: launches and stays up.
- **NOT verified:** a real end-to-end download driven through the GUI against a real server
  (engine is tested only against a local test server in `src/engine/tests.rs`).
  UI agent could not script clicks reliably, so not every click path was exercised.
- **Possible bug:** UI agent saw all table rows vanish once, not reproduced. Investigate if seen.
- Build is warning-free (`Segment::remaining` is `#[cfg(test)]`, `anyhow` removed).
- App icon: drawn procedurally in `src/icon_art.rs` (SDF renderer, no assets), used for the window
  icon and, via `build.rs` + `winresource`, embedded as a multi-size .ico in the exe.
  Preview PNGs: `$env:ICON_PREVIEW_DIR='<dir>'; cargo test icon_preview`.
- Windows will not let `cargo build --release` overwrite the exe while the app is running; close it first.
- Toolbar glyphs must exist in egui's bundled fonts (e.g. 🧹 rendered as an empty box; use ✔ etc.).
- Leftover build dirs from the swarm, safe to delete: `target-engine/`, `target-manager/`, `target-ui/`.

## Cross-platform notes
- Platform code lives behind `cfg`: `engine/segment.rs` (positional writes: `seek_write` vs
  `write_at`), `ui/shell.rs` (ShellExecuteW / `open` / `xdg-open`, reveal; Unix launchers are
  reaped on a helper thread), `ui/format.rs` (`local_offset_at(unix_secs)`: per-timestamp DST-aware
  offset via `SystemTimeToTzSpecificLocalTime` on Windows and `libc::localtime_r` on Linux/macOS/BSD;
  `libc` is a `cfg(unix)` dependency), `build.rs` (icon embedding only when the target OS is Windows).
- Default download folder: OS Downloads dir, else `<home>/Downloads`, else `.` (`model.rs`).
- File names are sanitized with the strict Windows rules on every OS, and name collisions are
  case-insensitive everywhere. This is intentional so files are portable.
- **Not verified locally:** Linux and macOS cannot be cross-checked from this Windows machine
  (`ring` needs a C cross compiler), so correctness there relies on
  `.github/workflows/ci.yml` (windows/ubuntu/macos: `cargo test` + release build + artifacts).
  After any push, check that all three CI jobs are green and fix platform failures first.
- Linux runtime needs: X11/Wayland, OpenGL, libxkbcommon, xdg-utils, xdg-desktop-portal.
- CI artifacts: Linux/macOS are `.tar.gz` (keeps the exec bit); macOS binary is unsigned (quarantine).
- The unix-only test `local_offset_follows_dst` sets `TZ`; keep it the only test that touches `TZ`.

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

## Commands (PowerShell on Windows; same cargo commands elsewhere)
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
