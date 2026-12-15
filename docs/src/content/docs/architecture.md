---
title: Architecture
description: Runtime boundaries, scan storage, classification, and safe deletion architecture in Pangkas Byte.
---

## Runtime Model

Pangkas Byte shares one React interface across the Tauri desktop app and web
preview. In desktop builds, Vite emits static TanStack Start SPA assets into
`.output/public` which Tauri packages locally. Desktop routes never depend on a
remote server or Node-only runtime imports.

### Unsigned Source Builds vs. Signed Mac App Store Builds

The default repository configuration (`src-tauri/tauri.conf.json` and default
Cargo features) builds unsigned, non-sandboxed desktop bundles with no Apple
Developer account or signing certificates required.

Mac App Store packaging is strictly opt-in for local maintainer builds:

- **Compile-time opt-in**: The `app-store` Cargo feature in
  `src-tauri/Cargo.toml` enables `sysinfo/apple-app-store` so App Store Connect
  binary checks do not encounter restricted process or IOKit symbols. In
  `app-store` and macOS App Sandbox builds, `OsOwnerProbe` queries running GUI
  applications through AppKit's `NSWorkspace.sharedWorkspace.runningApplications`
  API. Default builds keep full `sysinfo` owner-process inspection enabled.
- **Local-only signing config**: `scripts/build-appstore-macos.ts`
  (`bun run desktop:build:appstore`) renders
  `src-tauri/Entitlements.appstore.template.plist` into gitignored
  `*.local.plist` and `*.local.conf.json` files from local environment variables
  and embeds a local `.provisionprofile`.
- **Runtime sandbox detection**: On macOS, `src-tauri/src/app_identity.rs`
  checks `APP_SANDBOX_CONTAINER_ID`. Outside an App Sandbox, the app runs the
  direct desktop path (Full Disk Access guidance, `tauri-plugin-single-instance`,
  `sysinfo`-backed `OsOwnerProbe`, and standard `NSFileManager` bookmarks).
  Inside an App Sandbox, it skips `tauri-plugin-single-instance`, uses
  `NSWorkspace` in `OsOwnerProbe` to detect running GUI owner apps, persists
  security-scoped bookmarks via `src-tauri/src/macos_sandbox.rs`, prompts for
  folder access through the native file picker when a scan target is not yet
  granted, and uses security-scoped Trash restore handling.

## Scan Engine and Storage

- **Rust walker (`src-tauri/src/scan/`)**: Traverses targets in parallel,
  handles mount boundaries, symlinks, firmlinks, and Unix hardlink deduplication
  (Windows hardlinks are currently counted per path), and persists rollups and
  notable entries into a bounded local SQLite result store.
- **Query surface**: Explorer tree windows, treemap tiles, selection previews,
  and cleanup review chunks query bounded slices from SQLite (desktop) or a Web
  Worker (web preview) so large scans stay responsive.

## Classification and Protected Zones

Both TypeScript (`src/domain/classifier.ts`) and Rust
(`src-tauri/src/scan/classifier.rs`) evaluate the same embedded rule pack
(`src/domain/rule-pack-v1.json`). Protected system paths, personal content
roots, application profile roots, cloud-sync folders, and traversal segments are
vetoed before any item can reach **Safe to clean**.

## Safe Deletion and Restore

- Cleanup batches require a fresh scan authority token and re-validate every
  path, kind, protected-zone rule, and running owner process on the Rust
  backend before mutating disk state.
- Trash-mode cleanups record receipts in a local JSONL manifest
  (`src-tauri/src/deletion/manifest.rs`) so users can restore the latest batch
  until the OS Trash is emptied.

## Verification Layers

1. **Vitest unit tests**: Domain rules, wire codec, selection algebra, treemap
   layout, and React components.
2. **Rust unit and property tests**: Walker parity, SQLite query bounds,
   authority validation, and deletion/restore state machines.
3. **Managed Playwright E2E tests**: End-to-end user flows guarded by Gherkin
   specifications under `tests/e2e/specs/`.
