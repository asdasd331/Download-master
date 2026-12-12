# Download Master

A fast, lightweight, cross-platform download manager (Windows, Linux and macOS), written in
Rust. It splits files across multiple connections, resumes interrupted downloads, and keeps a
persistent queue, in the spirit of Internet Download Manager and the original Download Master.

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
- **Smart file names**: taken from `Content-Disposition` or the URL, sanitized so they are valid
  on every platform, and de-duplicated (`file (1).zip`).
- **Categories**: Compressed, Documents, Music, Video, Programs, Images and General, detected
  from the file extension.
- **Modern UI**: sortable table, multi-select, context menu, status bar, light and dark themes.

## Requirements

| Platform | Notes |
|---|---|
| Windows 10+ | No extra dependencies. |
| macOS | No extra dependencies. Files are opened with `open`. |
| Linux | A C compiler (`build-essential`) to build. At runtime: an X11 or Wayland session, OpenGL (`libgl1`), `libxkbcommon`, `xdg-utils` (to open files) and an `xdg-desktop-portal` backend (for the folder picker). |

To build from source you also need [Rust](https://rustup.rs) stable (developed with 1.100).

> The code has Windows, Linux and macOS code paths and a CI workflow
> ([.github/workflows/ci.yml](.github/workflows/ci.yml)) that builds and tests on all three.
> Windows is the development platform and has been smoke-tested by hand; the engine, manager and
> storage are covered by automated tests. Linux and macOS are covered by CI only, and the GUI
> has not been exercised there, so please report platform-specific problems.

## Build and run

```sh
cargo run --release
```

The binary is written to `target/release/download-master` (`download-master.exe` on Windows).
Each CI run also uploads binaries for all three systems as build artifacts. The Linux and macOS
ones are `.tar.gz` archives (`tar -xzf <file>` keeps the executable bit). The binaries are not
code-signed, so macOS blocks a downloaded one at first launch: run
`xattr -d com.apple.quarantine download-master` once (or allow it in System Settings, Privacy and
Security).

On Windows the app icon is embedded into the executable at build time and needs the Windows SDK
resource compiler (`rc.exe`). If it is missing, the build still succeeds but the exe has no icon.
On Linux and macOS the icon is applied to the window at runtime.

Run the tests with:

```sh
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
| `Ctrl+V` (`Cmd+V` on macOS) | Open the Add dialog with the link from the clipboard |
| `Ctrl+A` (`Cmd+A` on macOS) | Select all visible downloads |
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
- The queue and settings are saved to `state.json` in the per-user config directory chosen by
  the OS: `%APPDATA%\DownloadMaster\config` on Windows, `~/.config/downloadmaster` on Linux and
  `~/Library/Application Support/DownloadMaster` on macOS. A corrupt file is moved aside to
  `state.json.bak` and the app starts fresh.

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

```sh
DM_DEMO=1 cargo run          # PowerShell: $env:DM_DEMO = 1; cargo run
```
