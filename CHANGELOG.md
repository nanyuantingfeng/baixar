# Changelog

All notable changes to **Baixar** will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.0.4] - 2026-12-27

### Added

- **Chrome / Chromium Download Interceptor Extension (`extensions/chrome/`)**
  - Added a Manifest V3 browser extension that intercepts Chrome HTTP/HTTPS downloads in `chrome.downloads.onDeterminingFilename` (with an `onChanged` fallback and synchronous concurrency lock to eliminate duplicate handoffs), forwarding authenticated `Cookie`s (including `HttpOnly`), `Referer`, `User-Agent`, and resolved server filenames to Baixar, and safely falling back to native browser downloads when Baixar is offline.
  - Added webpage `magnet:?` click capture, `Option`/`Alt`+Click temporary single-download bypass, context-menu actions (link, media, multi-URL text selection), per-domain one-click bypass toggle, minimum size & extension filters, and automated `baixar-chrome-extension-v*.zip` packaging in GitHub Releases.
  - Built a clean flat single-surface Popup & Options UI with real-time live task streaming and synchronized completed-task cleanup.
- **Embedded Localhost Browser RPC & Real-Time SSE Bridge (`rpc`)**
  - Added a zero-extra-dependency localhost HTTP/1.1 RPC & Server-Sent Events bridge (`127.0.0.1:21300` by default) in `baixar-core` supporting `GET /api/v1/status`, sub-millisecond `watch`-driven `GET /api/v1/events` live progress streaming, `POST /api/v1/downloads` (with 2s URL idempotency deduplication), and `POST /api/v1/clear-stopped`.
  - Protected the localhost bridge against web-page CSRF / drive-by downloads via strict `Origin` filtering, mandatory `X-Baixar-Client` preflight enforcement, and optional constant-time `X-Baixar-Token` secret authentication, configurable live under *Settings -> General -> Browser Extension Bridge*.

### Changed

- **Flat Brand Logo & System Tray Icon Redesign (`assets/tray/`)**
  - Replaced legacy 3D skeuomorphic app and tray icons with crisp flat geometric vector artwork (`logo.svg`, `logo-active.svg`, `tray.svg`) and regenerated all `512×512` app icons, `@2x` monochrome menu-bar template icons, and multi-resolution Chrome extension icons.

## [0.0.3] - 2026-12-26

### Added

- **Auto-open Completed Files Setting (`auto_open_on_complete`)**
  - Added an **Auto-open File on Completion** (`下载完成后自动打开文件`) toggle under *Settings -> General -> Menu Bar & Notifications*, **disabled by default** (`false`) and backward-compatible with existing `settings.json` files via `#[serde(default)]`.
  - Switched `open_task_file` and `reveal_in_file_manager` fallback to `open::that_detached` so launching external handlers never blocks UI or event-bridge threads.
- **Dynamic Work-Stealing Segment Planner, Host Concurrency Learning & Happy Eyeballs DNS**
  - Added `planner` (`SegmentPlanner`) with 4 KiB-aligned initial tiling, adjacent non-receiving worker preemption, speed-weighted proportional splitting (`worth_splitting` RTT/floor guard), `claim`/`commit` separation, and `disk_wait`-aware stall rescue.
  - Added `host_limits` (`HostLimits` / `OwnConnection`) shared across downloads to learn per-host active connection caps (`429` / `503` / connection-refusal backoff with working-connection floors).
  - Added `dns` (`RacingDnsResolver`) implementing RFC 8305 Happy Eyeballs staggered dual-stack TCP connection racing with per-host winning-IP cache.

### Changed

- **High-Throughput HTTP/HTTPS Download Engine (`http_engine`)**
  - Forced HTTP/1.1 multi-TCP pooling (`.http1_only()`) for parallel `Range` transfers so multiple segments utilize independent TCP congestion windows instead of coalescing onto a single HTTP/2 stream.
  - Replaced separate `HEAD` + `GET` startup with a single streaming `GET` probe (`Range: bytes=0-`) that hands off non-seekable `200 OK` or unknown-length streams seamlessly without restarting.
  - Added overlapped pipelined `pwrite` / `seek_write` disk writers (`SegmentWriter`) with reusable `256 KiB` buffer pools, adaptive checkpoint flushing (`Synced`), slow/stalled worker shedding (`LinkMeter`), RFC 9110 strong validator + `If-Range` verification, 64-byte resume overlap checks, cross-host redirect credential scoping, and expired signed-redirect URL auto-refresh.
  - Lowered default `min_split_size` to `256 KiB` (minimum `16 KiB`) and default `retry_wait_secs` to `2s`, and added a 2s graceful shutdown drain for active HTTP tasks so partial progress checkpoints flush cleanly on quit.
- **Instant-Wake Bandwidth Limiter (`speed_limit`)**
  - Upgraded `BandwidthLimiter` with `tokio::sync::Notify` immediate wakeups when limits are raised or lifted, `era`/`earned` baseline marks, and unused token refunds on cancellation.

### Fixed

- **macOS `"Choose Application"` Popup on Download Completion**
  - Fixed `notify-rust` / `mac-notification-sys` triggering an AppleScript lookup for `"use_default"` (which caused macOS to pop up a modal **Choose Application** dialog whenever a download finished or failed) by resolving a LaunchServices-registered bundle identifier (`NSBundle.mainBundle` -> `app.baixar.Baixar` -> `com.apple.Finder`) via AppKit and binding `notify_rust::set_application` once before showing notifications.
- **Homebrew Cask & BitTorrent Fallback Polish**
  - Updated `packaging/homebrew/Casks/baixar.rb.tmpl` to use symbol syntax (`depends_on macos: :big_sur`) for Homebrew 7.0+ compatibility.
  - Preserved `ratelimits` and `trackers` when `BtEngine` falls back to an ephemeral listen port.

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

[Unreleased]: https://github.com/nanyuantingfeng/baixar/compare/v0.0.4...HEAD
[0.0.4]: https://github.com/nanyuantingfeng/baixar/compare/v0.0.3...v0.0.4
[0.0.3]: https://github.com/nanyuantingfeng/baixar/compare/v0.0.2...v0.0.3
[0.0.2]: https://github.com/nanyuantingfeng/baixar/compare/v0.0.1...v0.0.2
[0.0.1]: https://github.com/nanyuantingfeng/baixar/releases/tag/v0.0.1
