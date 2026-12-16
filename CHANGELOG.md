# Changelog

All notable changes to **Baixar** will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.0.2] - 2026-12-16

### Fixed

- **Memory, Thread & Resource Leaks**
  - Broke `CoreHandle` reference cycle in `baixar-event-bridge` via read-only `SnapshotReader`, closed broadcast senders on shutdown/drop, and handled `RecvError::Lagged` without terminating the bridge thread.
  - Fixed `CoreRunner::run` `tokio::select!` refutable branch so dropping all `CoreHandle`s cleanly shuts down the Tokio runtime thread instead of leaking it indefinitely.
  - Prevented unbounded `pending_toasts` growth while running tray-only with the main window hidden, capping queued visible toasts with a bounded ring buffer.
  - Cleaned up `bt_completed_notified`, `bt_seeding_started`, `last_bt_bytes`, `dirty_tasks`, orphaned `.torrent` metadata files, and `.partstate.json.tmp` staging artifacts across `ClearStopped`, task removal, and seeding stop.
  - Released large `.torrent` preview buffers when cancelling or navigating away from the Add Task view.
  - Wrapped macOS AppKit FFI allocations in `autoreleasepool`, guarded `NSVisualEffectView` attachment against duplicates, and reaped `open -R` child processes to avoid zombies.
- **Rate Limiter Livelock & Cancellation**
  - Fixed token-bucket livelock in `BandwidthLimiter::acquire` when chunk size exceeded the 0.25s burst window under low speed caps, and added `acquire_cancellable` plus cancellable single-stream retry waits.

### Changed

- **Core & UI Performance Optimizations**
  - Switched segmented HTTP worker coordination to `tokio::task::JoinSet` for immediate sibling cancellation on first failure, used zero-copy checkpoint serialization (`PartStateRef`), and made resumable part-state loading async.
  - Eliminated per-tick deep cloning of idle seeding BT tasks and per-tick `TaskFile` path allocations by checking `seed_time_mins` directly and applying flat `file_progress` updates in place.
  - Added structural & notification revision tracking (`tasks_structure_rev`, `notifications_rev`), cached snapshot task slices/stats, offloaded periodic SQLite dirty flushes via `spawn_blocking`, and skipped redundant `Local::now()` calls when schedule limiting is inactive.
  - Cached macOS `should_reduce_transparency()` checks, preformatted notification timestamps, switched `CachedSummary` top-12 storage mosaic to `select_nth_unstable_by`, skipped redundant download list re-sorting on progress ticks, and removed per-frame `Vec` cloning in the selection drawer.

## [0.0.1] - 2026-12-13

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

[Unreleased]: https://github.com/nanyuantingfeng/baixar/compare/v0.0.2...HEAD
[0.0.2]: https://github.com/nanyuantingfeng/baixar/compare/v0.0.1...v0.0.2
[0.0.1]: https://github.com/nanyuantingfeng/baixar/releases/tag/v0.0.1
