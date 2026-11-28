# wisp

**one wisp · many hands**

Wisp is a purple pixel download manager for Windows — a tiny gremlin that splits a file across many connections, survives a crash, and resumes exactly where it left off. Built with **Tauri 2 + Rust**, with a hand-made vanilla HTML/CSS/JS interface themed after Kurizu's Y2K pixel portfolio. Wisteria keeps the hoard.

![Wisp screenshot](docs/screenshot.png)

## what it does

- **segmented downloads** — HTTP `Range` requests split a file into blocks, handed to up to 16 parallel workers.
- **youtube + 1000 other sites** — paste a YouTube link and Wisp calls `yt-dlp` under the hood (install `yt-dlp.exe` on PATH or in `%APPDATA%\\dev.kurizu.wisp\\`). `ffmpeg` is optional but recommended for the best quality.
- **pause / resume** — cancels in-flight ranges, keeps every block's cursor on disk, picks up cleanly later.
- **crash-safe history** — downloads, block maps and settings live in JSON in the Tauri app data folder. Anything mid-flight is parked as paused on next boot.
- **live view** — per-file segment rail, speed, ETA, global sparkline, connection count, file map and speed chart in the details modal.
- **honest fallback** — servers without byte-range support are downloaded on a single connection, no fake progress.
- **local only** — no account, no telemetry, no cloud. Traffic only goes to the URLs you paste.

Not in this version: torrents, video/site sniffing, browser extension, scheduling. See the roadmap at the bottom.

## running it

Requirements: Rust 1.80+, Node 18+ (only for the Tauri CLI), and the usual [Tauri Windows prerequisites](https://tauri.app/start/prerequisites/) (WebView2 + MSVC build tools). For YouTube and other site downloads, install [`yt-dlp`](https://github.com/yt-dlp/yt-dlp/releases) (place `yt-dlp.exe` on PATH or in `%APPDATA%\\dev.kurizu.wisp\\`). `ffmpeg` is optional but recommended for best quality/merging.

```powershell
cd wisp
npm install
npm run dev        # tauri dev
npm run build      # NSIS installer in src-tauri/target/release/bundle/nsis
```

Or with a globally installed CLI:

```powershell
cargo install tauri-cli --version "^2"
cargo tauri dev
```

### browser extension (optional)

Wisp ships a tiny Chrome/Edge extension in `extension/`. It adds a right-click **Download with Wisp** item on links, images, video and audio.

1. Build and run Wisp once so the bridge is up (it listens on `127.0.0.1:17890`, falling back to 17899).
2. Open `chrome://extensions`, enable **Developer mode**, click **Load unpacked**, select the `extension/` folder.
3. Right-click any link → **Download with Wisp**. The popup shows bridge status and lets you scan ports if needed.

The bridge is a plain localhost HTTP API (`GET /ping`, `POST /add`), so any tool or script can queue downloads the same way.

Open `ui/index.html` in any browser. With no Tauri runtime present the app runs a small demo: sample downloads move, complete and misbehave so the whole theme can be reviewed. The `preview mode` chip in the titlebar makes it obvious. Real window controls, folder picker and file actions are desktop-only.

## layout

```
wisp/
├─ ui/                     # frontend, no build step
│  ├─ index.html           # app shell, SVG sprite, modals
│  ├─ css/app.css          # all the purple
│  ├─ js/app.js            # rendering, actions, demo mode
│  └─ assets/              # fonts + Wisteria sprites
├─ src-tauri/
│  ├─ src/
│  │  ├─ main.rs           # entry
│  │  ├─ lib.rs            # builder, plugins, state
│  │  ├─ commands.rs       # IPC surface
│  │  ├─ engine.rs         # probe, block scheduler, workers, persistence
│  │  └─ model.rs          # Download / Block / Status / Settings
│  ├─ capabilities/        # window + dialog + opener permissions
│  ├─ icons/               # generated from app-icon.svg
│  └─ tauri.conf.json
└─ app-icon.svg            # source for `tauri icon`
```

### how the engine works

1. `add_download` probes the URL with `Range: bytes=0-1`. A `206` means ranges are supported; the size comes from `Content-Range`. A `200` means single-connection mode.
2. The file is preallocated and split into blocks targeting roughly `connections × 6` chunks (512 KiB–16 MiB each).
3. Workers claim unowned blocks, stream their range, and update the block cursor as bytes land. A dropped connection retries the same cursor up to four times.
4. Pause flips the status to `pausing` and cancels the run token; workers release their blocks and the run parks as `paused`. Resume starts fresh workers from the stored cursors.
5. A 500 ms ticker samples speed, emits `wisp:downloads` to the UI, and persists JSON periodically and on every status change. Completion emits `wisp:done` for the toast + confetti.

### commands

`list_downloads`, `add_download`, `pause_download`, `resume_download`, `retry_download`, `remove_download`, `clear_completed`, `get_settings`, `save_settings`, `pick_folder`, `open_download`, `reveal_download`, `open_downloads_folder`.

### storage

- `%APPDATA%/dev.kurizu.wisp/downloads.json`
- `%APPDATA%/dev.kurizu.wisp/settings.json`
- partial files are written directly to the chosen save folder at their final path.

## design notes

- palette, 3px ink borders, hard offset shadows and pixel window chrome follow the portfolio: Chango for display, Quicksand for UI, Silkscreen for labels, Gaegu for commentary.
- the wallpaper is the "desktop"; the app is a floating window with a custom undecorated titlebar (`data-tauri-drag-region` + window controls).
- Wisteria reacts to state: idle chatter, happy sprite on completion, concern on errors, and pats on click.
- all motion is gated behind `prefers-reduced-motion`.

## roadmap

- queue-wide concurrency limit (currently every download runs immediately)
- per-download speed limit
- clipboard watcher for links
- bundle yt-dlp + ffmpeg so YouTube works out of the box
- signed auto-updates

## credits

- design + code: [Kurizu](https://github.com/Kurizu)
- Wisteria: original pixel gremlin, hoard keeper
- engine shape inspired by [prism-download-manager](https://github.com/FortoGraphy/prism-download-manager)
- built with [Tauri](https://tauri.app)

one wisp. many hands. ♡
