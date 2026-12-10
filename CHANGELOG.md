# Changelog

All notable changes to Pangkas Byte are documented in this file.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and
this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- Opt-in local Mac App Store packaging workflow (`bun run desktop:build:appstore`,
  `app-store` Cargo feature, `src-tauri/Info.plist`,
  `src-tauri/Entitlements.appstore.template.plist`, and `.gitignore` rules for
  local signing credentials and overrides) so open-source builds stay unsigned
  with no Apple account required.
- Runtime macOS App Sandbox support (`APP_SANDBOX_CONTAINER_ID` detection,
  persistent security-scoped folder bookmarks, sandbox-aware scan prompts and
  UI guidance, single-instance sandbox guard, and security-scoped Trash restore
  handling).
- Public Privacy Policy page at `site/public/privacy.html` linked from the site
  footer.

### Changed

- Changed the application bundle identifier from `dev.pangkasbyte.app` to
  `com.expertition360.pangkasbyte`. On first launch after upgrading from
  `v0.1.0`, Pangkas Byte automatically migrates existing settings and deletion
  restore history, cleans up stale legacy scan stores, and preserves the Windows
  NSIS installer publisher key (`pangkasbyte`) for in-place upgrades. On macOS,
  Full Disk Access is keyed to the bundle identifier, so existing users must
  re-enable Full Disk Access once after upgrading.

## [0.1.0] - 2026-12-01

### Added

- Initial open-source release of Pangkas Byte for macOS, Linux, and Windows.
- Local SQLite-backed filesystem scanner, treemap, explorer tree, and flat
  cleanup table.
- Transparent classification receipts with protected-zone vetoes, Trash-first
  cleanup, and exact restore manifests.
- Exabyte (`EB`) formatting in `formatBytes` for large sparse totals.

### Security and Safety

- Derived the user home directory from the OS account and fail closed when home
  is empty or a filesystem root.
- Blocked runtime cache overrides from targeting `~/Downloads`, top-level user
  directories, or protected folders.
- Prevented permanent deletion and tree validation from crossing filesystem
  mount boundaries, and hardened Unix permanent deletion with `openat`/`unlinkat`
  and `O_NOFOLLOW`.
- Prevented Windows Move to Trash from silently falling back to permanent
  deletion when the Recycle Bin is disabled, unavailable, or exceeded.
- Protected `.Trash`, `.Trashes`, and `$Recycle.Bin` from scan authorization and
  deletion.
- Enforced single-instance startup and lock-aware per-process scan stores so two
  app instances cannot delete each other's active SQLite stores.
- Added one-shot backend cleanup review tokens plus OS-native confirmation
  dialogs for permanent deletion and clearing cleanup history.
- Locked down Tauri capabilities to minimal event/dialog permissions, added
  `devCsp`, denied unexpected webview navigation and popups, and enabled
  `#![deny(unsafe_code)]` at the crate root.

### Fixed

- Replaced `LICENSE-APACHE` with the canonical Apache License 2.0 text and added
  `NOTICE`.
- Corrected the Debian package install command casing in `README.md`.
- Saturated scan-store rollups beyond `i64::MAX` as estimates instead of
  discarding the scan store, replaced SQLite `SUM(...)` byte aggregations with
  `TOTAL(...)`, and allowed sparse byte counts above `Number.MAX_SAFE_INTEGER`
  across the Tauri IPC boundary.
- Expanded Linux remote/FUSE mount classification, excluded remote scan roots,
  deduplicated local bind mounts, and guarded recursive SQLite CTEs against
  corrupt-store cycles.
- Fixed non-UTF-8 scan root lookup and non-UTF-8 unique-index collisions, added
  worker-panic cleanup guards, bounded the read connection pool, enforced `0600`
  store file mode from creation, checked object identity during interrupted
  Trash recovery, and bounded unresolved manifest retention.
