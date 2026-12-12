# Changelog

All notable changes to **Baixar** will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.1.0] - 2026-12-13

### Added

- **Pure-Rust Dual Download Engine (`baixar-core`)**
  - Multi-segment HTTP/HTTPS downloader powered by `reqwest` + `tokio` with `Range` resume, `.baixar` staging files, buffered disk writes (`256 KiB` / `512 KiB`), `.partstate.json` checkpointing, custom headers/UA/Referer/Cookie, and HTTP/SOCKS proxy support.
  - Embedded BitTorrent & Magnet engine powered by `librqbit` 9.x with DHT, UPnP, selective multi-file download, seeding ratio limits, and live peer/tracker telemetry.
  - Smart input parser supporting HTTP/HTTPS URLs, `magnet:` URIs, bare InfoHashes, `.torrent` drag-and-drop/file picker, and `cURL` commands.
  - Three-tier bandwidth limiting (`Standard`, `Limited`, and `Auto` scheduled/adaptive caps) backed by a `parking_lot`-locked async token bucket.
  - Concurrent public BitTorrent tracker sync (`ngosang` / `XIU2` presets + custom trackers) with deduplication.
  - SQLite WAL persistence (`baixar.db`) with batch dirty flushes and atomic `settings.json` persistence with automatic corruption backup/recovery.
- **Native System Tray & macOS Menu Bar (`baixar-tray`)**
  - Silent menu bar / tray residence (`NSApplicationActivationPolicy::Accessory` on macOS — no Dock icon).
  - Live `↓ / ↑` menu bar throughput speedometer, native context menu, and bilingual Chinese / English localization.
  - Custom Baixar squircle brand icons and monochrome `@2x` macOS template tray artwork embedded at compile time.
- **macOS Liquid Glass Desktop UI (`baixar-app`)**
  - Native `NSVisualEffectView` (`UnderWindowBackground` + `BehindWindow` + `Active`) frosted glass shell with Light & Dark appearances and automatic fallback when macOS **Reduce Transparency** is enabled.
  - Compact `780 × 660` unified transparent top navigation bar (`46px`) with floating glass tabs, quick `+ New` CTA, and top-right glass capsule controls.
  - Downloads workspace with tri-state batch selection toolbar, expandable selection drawer, live throughput sparkline, and **inline expandable task details** (progress/speed/ETA, quick action pills, selectable Save Path / Source URL / InfoHash / Peers & Splits, and interactive BT multi-file checkboxes).
  - Transfer Overview dashboard with Hero Metrics, Glass-in-Glass live sparkline (`45°` idle hatch texture), 16-color storage distribution mosaic, speed-limit switcher, and Tracker list.
  - Inset-Grouped Settings view with real-time Light/Dark/System theme and Chinese/English language switching.
  - Notification Center with direct jump-to-task inline expansion and OS completion/error notifications.
- **Project Infrastructure**
  - Cross-platform GitHub Actions CI (`macOS`, `Linux`, `Windows` + Intel Mac cross-check) and tagged Release pipeline generating signed macOS `.app` bundles, binaries, and `SHA256SUMS.txt`.
  - Homebrew Cask & Formula templates (`packaging/homebrew/`), renderer script (`scripts/render-homebrew.sh`), and automated publishing to `nanyuantingfeng/homebrew-tap` on stable releases.
  - CLI `--version` / `--help` flags for `baixar`.

[Unreleased]: https://github.com/nanyuantingfeng/baixar/compare/v0.1.0...HEAD
[0.1.0]: https://github.com/nanyuantingfeng/baixar/releases/tag/v0.1.0
