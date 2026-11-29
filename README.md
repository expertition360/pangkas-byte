# Pangkas Byte

A local-only, open-source disk usage analyzer and safe cleanup desktop utility
for macOS, Linux, and Windows.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/explorer-rings-dark.png" />
  <source media="(prefers-color-scheme: light)" srcset="docs/screenshots/explorer-rings-light.png" />
  <img alt="Pangkas Byte Explorer treegrid paired with the concentric Rings Chart" src="docs/screenshots/explorer-rings-light.png" />
</picture>

## Screenshots

### Safe to Clean Across All Pages

Filter directly to **Safe to clean** items in a largest-first list and select
all eligible matches across every page, with selected paths highlighted on the
directory chart.

![Safe to clean selection across all pages](docs/screenshots/safe-to-clean.png)

### Treemap Chart View

Switch between the concentric **Rings Chart** and **Treemap Chart** from the
chart footer while keeping Explorer selection synchronized.

![Treemap chart view](docs/screenshots/treemap-view.png)

### Category-Grouped Cleanup Review

Inspect every cleanup root grouped by category and verdict before moving items
to Trash.

![Category-grouped cleanup review](docs/screenshots/cleanup-review.png)

## Beta Software Notice

Pangkas Byte is public beta software that deletes files you confirm for cleanup.

- **Trash first by default**: Deletions move to your operating system Trash by
  default and record a local manifest so you can restore the last cleanup batch
  until Trash is emptied.
- **Evidence on every item**: Items classified as **Safe to clean** or
  **Review first** expose their full scoring receipt, category deletion cost,
  and veto reasons before any cleanup runs.
- **Review-first safeguard**: Items marked **Review first** can only move to
  Trash. Permanent deletion is available only as an explicit opt-in checkbox on
  all-safe batches and cannot be undone.
- **100% local**: Scans, SQLite result stores, settings, and deletion manifests
  stay on your machine. Nothing is uploaded and no telemetry is sent.

## What It Does

1. Walks your home folder, a single selected folder, or a whole volume with a
   parallel Rust filesystem scanner.
2. Classifies items into **Safe to clean** or **Review first** with a versioned,
   embedded rule pack, plus independent **Large** and **Stale** discovery flags.
3. Presents a minimalist split-pane desktop workbench pairing a parent-first,
   largest-first Explorer treegrid (with flat filtered lists and cross-page
   **Safe to clean** selection) with a concentric **Rings Chart** and
   **Treemap Chart** switcher plus a docked item inspector.
4. Cleans only after a category-grouped review screen, moving items in bounded
   batches with per-item failure reporting, owner-process skips, retry, and
   one-click restore.

## Install

Prebuilt release packages and `SHA256SUMS.txt` checksums are published on
[GitHub Releases](https://github.com/expertition360/pangkas-byte/releases).
Beta builds are currently **unsigned** (no Apple Developer ID or Windows code
signing certificate yet).

### macOS

1. Download the universal `.dmg` (`Pangkas-Byte_*_universal.dmg`) from GitHub
   Releases and drag **Pangkas Byte.app** into `/Applications`.
2. Because beta builds are unsigned, macOS may quarantine browser downloads.
   Inspect the SHA-256 checksum against `SHA256SUMS.txt`, then remove the
   quarantine attribute if macOS blocks launch:

   ```sh
   xattr -dr com.apple.quarantine "/Applications/Pangkas Byte.app"
   ```

3. **Full Disk Access**: To scan protected directories such as `~/Library` or
   whole disks without unreadable gaps, open **System Settings -> Privacy &
   Security -> Full Disk Access**, add **Pangkas Byte**, and reopen the app.

### Windows

1. Download the NSIS installer (`Pangkas Byte_*_x64-setup.exe`) from GitHub
   Releases and verify its SHA-256 checksum against `SHA256SUMS.txt`.
2. Because beta builds are unsigned, Windows SmartScreen may show a warning.
   Choose **More info -> Run anyway** after verifying the checksum.

### Linux

Download either the `.AppImage` or `.deb` package from GitHub Releases and
verify its SHA-256 checksum against `SHA256SUMS.txt`:

```sh
# AppImage
chmod +x "Pangkas Byte_"*.AppImage
./"Pangkas Byte_"*.AppImage

# Debian / Ubuntu
sudo apt install ./pangkas-byte_*.deb
```

## Build From Source

### Prerequisites

- **Bun** 1.3 or newer
- **Rust** 1.90 or newer (via `rustup`)
- **Platform webview dependencies**:
  - **macOS**: Xcode Command Line Tools (`xcode-select --install`)
  - **Linux (Debian / Ubuntu)**:
    ```sh
    sudo apt install libwebkit2gtk-4.1-dev libgtk-3-dev \
      libayatana-appindicator3-dev librsvg2-dev build-essential pkg-config
    ```
  - **Windows**: Visual Studio C++ Build Tools and WebView2 (preinstalled on
    Windows 10/11)

### Commands

```sh
bun install

# Web preview (runs with a built-in demo volume)
bun run dev

# Native desktop app in development mode
bun run desktop:dev

# Native release bundle (.app/.dmg on macOS, NSIS on Windows, AppImage/.deb on Linux)
bun run desktop:build
```

### Verification Suite

```sh
bun run check        # Prettier + TypeScript 7 (@typescript/native)
bun run lint         # Oxlint
bun run test         # Vitest unit tests
bun run build        # Production web build
bun run docs:build   # Astro Starlight documentation build
bunx playwright install chromium
bun run test:e2e     # Managed Playwright E2E suite
cargo fmt --manifest-path src-tauri/Cargo.toml --check
cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings
cargo test --manifest-path src-tauri/Cargo.toml
```

## Security and Contributing

- Security issues and dangerous classification rules: see
  [SECURITY.md](SECURITY.md).
- Contribution workflow and rule-pack guidelines: see
  [CONTRIBUTING.md](CONTRIBUTING.md).

## License and Branding

Code in this repository is dual-licensed under **MIT OR Apache-2.0**
([LICENSE-MIT](LICENSE-MIT) / [LICENSE-APACHE](LICENSE-APACHE)), copyright
Expertition360.

The **Pangkas Byte** name, the **Expertition360** logo, and brand artwork under
`src/assets/brand/` and `src-tauri/icons/` are **not** included in the code
license. Forks may not reuse them in ways that imply official endorsement.
