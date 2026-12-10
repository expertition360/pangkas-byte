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

To build an unsigned release desktop installer or bundle for your current
platform (no Apple Developer account or signing certificates required):

```bash
bun run desktop:build
```

Maintainers publishing signed, sandboxed Mac App Store packages from a local
macOS machine use the opt-in `bun run desktop:build:appstore` script. It reads
signing identities and provisioning profile paths from environment variables and
writes only gitignored `*.local.*` config files.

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

## macOS Permissions

- **Direct builds and local source builds**: If a scan reports unreadable
  folders on macOS, open **System Settings -> Privacy & Security -> Full Disk
  Access**, add **Pangkas Byte**, reopen the app, and scan again.
- **Mac App Store builds (App Sandbox)**: macOS App Sandbox uses explicit
  folder permissions instead of Full Disk Access. Pick the folder or volume you
  want to scan when prompted; Pangkas Byte saves a local security-scoped
  bookmark so you do not have to re-select that folder on every launch.

In both modes, Pangkas Byte reports unreadable paths explicitly rather than
treating them as zero bytes.
