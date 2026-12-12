# Contributing to Baixar

Thank you for your interest in contributing to **Baixar**!

## Prerequisites

- **Rust**: 1.88+ (Edition 2024)
- **macOS**: Xcode Command Line Tools (`xcode-select --install`)
- **Linux**: `libgtk-3-dev`, `libayatana-appindicator3-dev`, `libxdo-dev`, `libxkbcommon-dev`, `libwayland-dev`, `pkg-config`
- **Windows**: Visual Studio Build Tools (MSVC)

## Development Workflow

```bash
# Run with main panel visible on startup
cargo run -p baixar-app -- --show

# Run full workspace tests
cargo test --workspace

# Run Clippy with warnings denied (matches CI)
cargo clippy --workspace --all-targets -- -D warnings

# Render offscreen 780x660 Light & Dark UI previews for visual verification
BAIXAR_RENDER_PREVIEW_DIR=target/qa-previews \
  cargo test -p baixar-app renders_all_liquid_glass_views_in_light_and_dark_modes
```

## Workspace Structure

- `crates/baixar-core`: Pure-Rust headless download engines (HTTP/HTTPS & BitTorrent), SQLite WAL persistence, settings, tracker sync, and bandwidth limiting.
- `crates/baixar-tray`: Native system tray icon, context menu, and macOS menu bar speedometer.
- `crates/baixar-app`: Native CPUI Liquid Glass desktop interface and macOS `NSVisualEffectView` integration.

## Pull Request Guidelines

1. Keep changes focused and atomic.
2. Follow [Conventional Commits](https://www.conventionalcommits.org/) (`feat:`, `fix:`, `perf:`, `docs:`, `chore:`).
3. Ensure `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` pass cleanly.
4. For UI changes, verify both **Light** and **Dark** appearances and attach screenshots to your PR.
