<div align="center">
  <img src="assets/tray/baixar-tray-colorful-normal.png" alt="Baixar App Icon" width="112" height="112" />
  <h1>Baixar</h1>
  <p><strong>Native Pure-Rust &amp; macOS Liquid Glass System Tray Download Manager</strong></p>
  <p>HTTP/HTTPS Multi-Segment · BitTorrent &amp; Magnet · Zero Electron / Node / aria2 Dependencies</p>

  <p>
    <a href="https://github.com/nanyuantingfeng/baixar/actions/workflows/ci.yml">
      <img src="https://github.com/nanyuantingfeng/baixar/actions/workflows/ci.yml/badge.svg" alt="CI" />
    </a>
    <a href="https://github.com/nanyuantingfeng/baixar/releases">
      <img src="https://img.shields.io/github/v/release/nanyuantingfeng/baixar?include_prereleases&style=flat" alt="Release" />
    </a>
    <a href="LICENSE">
      <img src="https://img.shields.io/badge/license-MIT-blue.svg" alt="License: MIT" />
    </a>
    <img src="https://img.shields.io/badge/rust-1.88%2B%20(2024)-orange.svg" alt="Rust 1.88+" />
    <img src="https://img.shields.io/badge/platform-macOS%20%7C%20Linux%20%7C%20Windows-lightgrey.svg" alt="Platforms" />
  </p>
</div>

---

**Baixar** is a lightweight, high-performance native desktop download manager written in pure Rust with [CPUI](https://cpui.io/). It embeds both a multi-segment HTTP/HTTPS downloader and a full BitTorrent/Magnet engine inside a single native binary — no Electron runtime, no Node.js, and no external `aria2c` daemon.

## Highlights

- **Embedded Dual Pure-Rust Engine**
  - **HTTP / HTTPS**: Multi-segment parallel range downloads (`reqwest` + `tokio`), resumable `.baixar` staging with async `.partstate.json` checkpoints, buffered disk I/O (`256 KiB` / `512 KiB`), custom `User-Agent` / `Referer` / `Cookie` / headers, and HTTP/SOCKS5 proxy support.
  - **BitTorrent / Magnet**: Built-in `librqbit` 9.x session with DHT, UPnP, drag-and-drop `.torrent` preview, inline selective multi-file download, seeding ratio controls, and concurrent public tracker aggregation (`ngosang` / `XIU2` + custom trackers).
  - **Smart Link & cURL Parsing**: Paste plain URLs, `magnet:` links, bare 40-char InfoHashes, or raw `curl ...` commands copied from browser DevTools.
- **Native macOS Sequoia / Tahoe Liquid Glass UI**
  - True behind-window macOS `NSVisualEffectView` translucency across Light and Dark modes, with automatic high-contrast solid fallback when **Reduce Transparency** is enabled in macOS Accessibility.
  - Compact `780 × 660` frameless unified transparent top navigation bar (`46px`) with floating glass tabs and real-time theme & language (Chinese / English) switching.
  - **Inline Expandable Task Details**: Click any task row to expand progress/speed/ETA telemetry, quick action pills (Open, Reveal in Finder, Copy URL, Pause/Resume/Retry), selectable paths/URLs/InfoHash, and interactive BT file selection checkboxes directly in place.
  - **Transfer Overview Dashboard**: Hero monospace metrics, Glass-in-Glass real-time speed sparkline, 16-color storage distribution mosaic, 3-tier speed limit control, and synced Tracker inventory.
- **System Tray First**
  - Runs silently in the menu bar (`LSUIElement` / `Accessory` mode on macOS — zero Dock clutter) with live `↓ / ↑` menu bar throughput speedometer.
  - Click the tray icon from any window or macOS Space to immediately raise and focus Baixar; click again when frontmost to hide.
- **Reliable Persistence & Speed Control**
  - Three-tier speed limits (**Standard**, **Limited**, and **Auto** time-window / adaptive link caps) via an async token bucket.
  - SQLite WAL database (`baixar.db`) for tasks, files, transfer totals, notifications, and trackers, plus atomic `settings.json` writes with automatic corruption backup/recovery.

## Installation

### Homebrew (macOS & Linux)

```bash
# macOS desktop app (installs Baixar.app + baixar command in PATH)
brew install --cask nanyuantingfeng/tap/baixar

# Standalone CLI / tray binary (macOS Apple Silicon, Intel & Linux x86_64)
brew install --formula nanyuantingfeng/tap/baixar
```

### Prebuilt Releases

Download the latest release for your platform from the [GitHub Releases](https://github.com/nanyuantingfeng/baixar/releases) page:

- **macOS (Apple Silicon / Intel)**: `Baixar-v*-macos-arm64.app.zip` or `Baixar-v*-macos-x86_64.app.zip` (unzip and drag `Baixar.app` to `/Applications`), or standalone CLI tarball `baixar-v*-macos-*.tar.gz`.
- **Linux (`x86_64`)**: `baixar-v*-linux-x86_64.tar.gz`
- **Windows (`x86_64`)**: `baixar-v*-windows-x86_64.zip`

> **macOS Gatekeeper note**: Releases are ad-hoc signed. If macOS blocks the first launch, run `xattr -cr /Applications/Baixar.app` or right-click → **Open**.

### Build from Source

Requires **Rust 1.88+** (Edition 2024).

```bash
git clone https://github.com/nanyuantingfeng/baixar.git
cd baixar

# Build optimized release binary (target/release/baixar)
cargo build --release -p baixar-app

# Launch in background tray mode (click tray icon to toggle panel)
./target/release/baixar

# Or launch with the main window shown immediately
./target/release/baixar --show
```

On **Linux**, install the GTK / AppIndicator development headers before building:

```bash
sudo apt-get update && sudo apt-get install -y \
  libgtk-3-dev libayatana-appindicator3-dev libxdo-dev \
  libxkbcommon-dev libwayland-dev pkg-config
```

## Architecture

```text
baixar/
├── assets/tray/                  # Embedded brand squircle & @2x macOS template tray icons
├── crates/
│   ├── baixar-core/              # Headless pure-Rust download engine & state manager
│   │   ├── http_engine.rs        # Multi-segment reqwest + tokio HTTP/HTTPS downloader
│   │   ├── bt_engine.rs          # Embedded librqbit 9.x BitTorrent / Magnet engine
│   │   ├── speed_limit.rs        # 3-tier speed limit policy + async token bucket
│   │   ├── tracker.rs            # Concurrent public tracker sync (ngosang / XIU2)
│   │   ├── db.rs                 # SQLite (WAL) persistence & batched dirty flushes
│   │   ├── settings.rs           # Atomic settings.json with corruption recovery
│   │   ├── sanitize.rs           # Cross-platform filename sanitization & collision handling
│   │   ├── url_parser.rs         # URL / Magnet / InfoHash / cURL parser
│   │   └── manager.rs            # Unified async scheduler, snapshots & event broadcast
│   ├── baixar-tray/              # Cross-platform system tray, menu & macOS speedometer
│   └── baixar-app/               # CPUI native Liquid Glass UI & macOS AppKit bridge
├── packaging/homebrew/           # Homebrew Cask & Formula templates
├── scripts/render-homebrew.sh    # Renders Cask & Formula with release SHA-256 checksums
└── .github/workflows/            # Cross-platform CI, Release & Homebrew tap automation
```

## Configuration & Environment Variables

| Variable | Description | Default |
| --- | --- | --- |
| `BAIXAR_DATA_DIR` | Custom directory for `baixar.db` and `settings.json` | OS app data dir (macOS: `~/Library/Application Support/app.baixar.Baixar`) |
| `RUST_LOG` | Custom `tracing` log filter | `info,librqbit=error,...` |
| `BAIXAR_RENDER_PREVIEW_DIR` | Output folder for offscreen Light/Dark UI QA renders during `cargo test` | Disabled |

## Development & Testing

```bash
# Run workspace tests (core engine + offscreen Liquid Glass UI renders)
cargo test --workspace

# Strict lint check (matches CI)
cargo clippy --workspace --all-targets -- -D warnings

# Generate 780x660 Light & Dark UI preview PNGs
BAIXAR_RENDER_PREVIEW_DIR=target/qa-previews \
  cargo test -p baixar-app renders_all_liquid_glass_views_in_light_and_dark_modes
```

See [CONTRIBUTING.md](CONTRIBUTING.md) for detailed contributor guidelines and [CHANGELOG.md](CHANGELOG.md) for release history.

## License

Licensed under the [MIT License](LICENSE) © 2026 [nanyuantingfeng](https://github.com/nanyuantingfeng).
