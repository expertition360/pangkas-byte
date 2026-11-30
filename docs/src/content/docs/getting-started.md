---
title: Getting started
description: Install, run, and build Pangkas Byte on macOS, Linux, or Windows.
---

## Prerequisites

- **Bun** 1.3 or newer
- **Rust** 1.90 or newer (via `rustup`)
- **Platform webview dependencies**:
  - **macOS**: Xcode Command Line Tools (`xcode-select --install`)
  - **Linux (Debian / Ubuntu)**: `libwebkit2gtk-4.1-dev`, `libgtk-3-dev`,
    `libayatana-appindicator3-dev`, `librsvg2-dev`, `build-essential`,
    `pkg-config`
  - **Windows**: Visual Studio C++ Build Tools and WebView2
- **Playwright Chromium** (optional, for end-to-end browser tests)

## Install Dependencies

```bash
bun install
bunx playwright install chromium
```

## Run the Web Preview

```bash
bun run dev
```

The web preview runs at `http://localhost:3000` using a built-in demo volume so
every scanning, inspection, Trash, and restore step works without touching real
files.

## Run the Desktop App

```bash
bun run desktop:dev
```

To build a release desktop installer or bundle for your current platform:

```bash
bun run desktop:build
```

## Run Documentation Locally

```bash
bun run docs:dev
```

## Verify Changes

```bash
bun run verify
bun run test:e2e
cargo fmt --manifest-path src-tauri/Cargo.toml --check
cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings
cargo test --manifest-path src-tauri/Cargo.toml
```

## macOS Full Disk Access

If a scan reports unreadable folders on macOS, open **System Settings ->
Privacy & Security -> Full Disk Access**, add **Pangkas Byte**, reopen the app,
and scan again. Pangkas Byte reports unreadable paths explicitly rather than
treating them as zero bytes.
