# Download Master (Rust) — plan

A desktop download manager in the spirit of Download Master / IDM: queue, multi-connection
segmented downloads, pause/resume, categories, speed limit, clipboard URL capture.

## Stack
- GUI: `eframe`/`egui` (native, single executable, runs on Windows, Linux and macOS)
- Async: `tokio` + `reqwest` (rustls, streaming)
- Persistence: `serde_json` file in the user's config dir (`directories`)
- File dialogs: `rfd`; clipboard: `arboard`

## Architecture (3 layers, strict interfaces in `src/model.rs`)

```
 ui (egui)  --calls-->  Manager  --EngineCmd-->  Engine (tokio tasks)
    ^                      ^                          |
    |                      +------EngineEvent---------+
    +---- reads Manager.downloads / settings each frame
```

| Module | Owner | Responsibility |
|---|---|---|
| `src/model.rs` | scaffold (frozen) | shared types: Download, Segment, Status, Settings, EngineCmd, EngineEvent |
| `src/engine/` | Agent ENGINE | HEAD/Range probe, N-segment parallel download, resume from segment state, retries w/ backoff, global speed limiter, pause/cancel, preallocated file, progress + speed events |
| `src/manager.rs`, `src/store.rs` | Agent MANAGER | download list, queue scheduler (max concurrent), add/pause/resume/remove, event pump, filename derivation + dedupe, category by extension, JSON persistence (atomic write), clipboard URL watcher, crash recovery (Downloading -> Paused on load) |
| `src/ui/`, `src/main.rs` | Agent UI | egui app: toolbar, category sidebar, sortable downloads table w/ progress bars, add-URL dialog (multi-URL paste), settings window, context menu, status bar with total speed, dark/light theme |

## Frozen contracts
All cross-module types live in `src/model.rs`. Public signatures in stubs
(`engine/mod.rs`, `manager.rs`) must not change; fill in bodies and add private items freely.
Each agent edits ONLY its own files.

## Done criteria
- `cargo build --release` has no errors/warnings-as-errors
- Downloads a real file with 4+ connections, pause/resume works, survives app restart
- Unit tests for filename derivation, segment splitting, category mapping
