# Download Master

A fast, lightweight download manager for Windows, written in Rust. It splits files across
multiple connections, resumes interrupted downloads, and keeps a persistent queue, in the
spirit of Internet Download Manager and the original Download Master.

## Features

- **Multi-connection downloads**: each file is split into up to 16 segments fetched in parallel
  using HTTP `Range` requests. Servers without range support fall back to a single stream.
- **Pause and resume**: progress is tracked per segment, so downloads resume where they stopped,
  even after the app is closed or crashes.
- **Automatic retries**: exponential backoff with jitter; permanent errors (most 4xx) fail fast
  with a readable message.
- **Queue**: set how many downloads run at once; the rest wait their turn.
- **Speed limit**: a global limit in KiB/s that can be changed while downloads are running.
- **Clipboard capture**: copy a link and the Add dialog opens with it filled in.
- **Bulk add**: paste many URLs at once, one per line. Invalid lines are flagged and skipped.
- **Smart file names**: taken from `Content-Disposition` or the URL, sanitized for Windows, and
  de-duplicated (`file (1).zip`).
- **Categories**: Compressed, Documents, Music, Video, Programs, Images and General, detected
  from the file extension.
- **Modern UI**: sortable table, multi-select, context menu, status bar, light and dark themes.

## Requirements

- Windows 10 or newer
- [Rust](https://rustup.rs) stable (developed with 1.100) to build from source

## Build and run

```powershell
cargo run --release
```

The executable is written to `target\release\download-master.exe`.

The app icon is embedded into the executable at build time and needs the Windows SDK resource
compiler (`rc.exe`). If it is missing, the build still succeeds but the exe has no icon.

Run the tests with:

```powershell
cargo test
```

## Usage

1. Click **Add URL** (or copy a link while the app is open).
2. Choose the save folder and, for a single link, an optional file name.
3. Downloads start automatically; pause, resume, or remove them from the toolbar or the
   right-click menu.

### Keyboard shortcuts

| Key | Action |
|---|---|
| `Ctrl+V` | Open the Add dialog with the link from the clipboard |
| `Ctrl+A` | Select all visible downloads |
| `Space` | Pause or resume the selection |
| `Delete` | Remove the selection from the list (files are kept) |
| `Esc` | Close the open dialog |

### Settings

Default download folder, maximum concurrent downloads (1-10), connections per download (1-16),
speed limit, auto-start, clipboard watching, retries and dark mode.

A changed user agent takes effect on the next launch.

## Data and files

- Unfinished downloads are stored next to their target as `<name>.dmpart` and renamed when
  complete.
- The queue and settings are saved to `%APPDATA%\DownloadMaster\config\state.json`. A corrupt
  file is moved aside to `state.json.bak` and the app starts fresh.

## Project layout

| Path | Purpose |
|---|---|
| `src/engine/` | Download engine: probing, segmented transfer, retries, speed limiter |
| `src/manager.rs` | Download list, queue scheduler, naming, clipboard watcher |
| `src/store.rs` | Atomic JSON persistence |
| `src/model.rs` | Types shared between the layers |
| `src/ui/` | egui front end |
| `src/icon_art.rs` | Procedurally drawn app icon, shared by the window and `build.rs` |

Design notes are in [PLAN.md](PLAN.md); working notes for contributors and AI assistants are in
[CLAUDE.md](CLAUDE.md).

## Debug helpers

In debug builds, set `DM_DEMO=1` to fill the table with fake rows, and `DM_DEMO_OPEN=add`,
`settings` or `delete` to open a dialog at startup. Demo data is never saved.

```powershell
$env:DM_DEMO = 1; cargo run
```
