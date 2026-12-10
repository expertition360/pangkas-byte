# Pangkas Byte

A local-only, open-source disk usage analyzer and safe cleanup desktop utility
for macOS, Linux, and Windows.

<a href="https://www.producthunt.com/posts/pangkas-byte?embed=true&utm_source=badge-featured&utm_medium=badge&utm_campaign=badge-pangkas-byte" target="_blank" rel="noopener noreferrer">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://api.producthunt.com/widgets/embed-image/v1/featured.svg?post_id=1341122&theme=dark" />
    <source media="(prefers-color-scheme: light)" srcset="https://api.producthunt.com/widgets/embed-image/v1/featured.svg?post_id=1341122&theme=light" />
    <img alt="Pangkas Byte - Open-source disk analyzer with safe cleanup receipts | Product Hunt" src="https://api.producthunt.com/widgets/embed-image/v1/featured.svg?post_id=1341122&theme=light" width="250" height="54" />
  </picture>
</a>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/explorer-rings-dark.png" />
  <source media="(prefers-color-scheme: light)" srcset="docs/screenshots/explorer-rings-light.png" />
  <img alt="Pangkas Byte Explorer treegrid paired with the concentric Rings Chart" src="docs/screenshots/explorer-rings-light.png" />
</picture>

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

1. Download the NSIS installer (`Pangkas-Byte_*_x64-setup.exe`) from GitHub
   Releases and verify its SHA-256 checksum against `SHA256SUMS.txt`.
2. Because beta builds are unsigned, Windows SmartScreen may show a warning.
   Choose **More info -> Run anyway** after verifying the checksum.

### Linux

Download either the `.AppImage` or `.deb` package from GitHub Releases and
verify its SHA-256 checksum against `SHA256SUMS.txt`:

```sh
# AppImage
chmod +x Pangkas-Byte_*.AppImage
./Pangkas-Byte_*.AppImage

# Debian / Ubuntu
sudo apt install ./Pangkas-Byte_*.deb
```

## Usage Video

Walk through a local scan, scoring receipt check, **Safe to clean** selection,
**Rings** to **Treemap** chart toggle, and Trash-first cleanup in 19 seconds.

[![Pangkas Byte 16:9 usage video preview](docs/media/pangkas-byte-usage-preview.gif)](docs/media/pangkas-byte-usage.mp4)

[Watch the full 1080p usage video with audio (MP4)](docs/media/pangkas-byte-usage.mp4)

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
- **Recommendations are heuristic, not guarantees**: **Safe to clean** verdicts
  are rule-based suggestions derived from path, age, size, and extension
  signals. They cannot detect whether a custom workflow or third-party app
  stores important data, offline caches, or logs inside a standard cache or temp
  folder. Always verify listed paths in the review screen before confirming
  cleanup, and report any misclassified path through [SECURITY.md](SECURITY.md)
  or the **Verdict dispute** issue template.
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

## Comparison

Pangkas Byte builds on workflows popularized by
[TreeSize](https://www.jam-software.com/treesize) and
[GNOME Disk Usage Analyzer (Baobab)](https://apps.gnome.org/Baobab/). Each tool
solves a different set of priorities:

| Capability                | Pangkas Byte (Public Beta)                                             | TreeSize (Free / Professional)                                      | GNOME Disk Usage Analyzer (Baobab)                    |
| ------------------------- | ---------------------------------------------------------------------- | ------------------------------------------------------------------- | ----------------------------------------------------- |
| Platforms                 | macOS, Linux, Windows                                                  | Windows only                                                        | Linux and Unix-like desktops                          |
| License                   | Open source (`MIT OR Apache-2.0`)                                      | Proprietary (Freeware for personal use; paid Professional)          | Open source (`GPL-2.0-or-later`)                      |
| Core scan engine          | Parallel Rust walker with OS bulk APIs and disk-backed SQLite store    | Direct NTFS Master File Table (MFT) parsing on local Windows drives | Native GTK / GIO directory traversal                  |
| Visualizations            | Explorer treegrid + inline bars + Rings Chart + Treemap Chart          | Explorer tree + inline bars + Treemap + charts (Pro)                | Folder list + Rings Chart + Treemap Chart             |
| Cleanup recommendations   | Built-in 21-category rule pack, additive score, hard vetoes, receipts  | Manual review; custom search filters and duplicate finder (Pro)     | Analysis only (manual delete/trash per folder)        |
| Safe batch cleanup        | Category-grouped review, Trash-first, owner-process skips, restore log | Explorer delete / bulk move and archive actions (Pro)               | Single-item move to Trash                             |
| Remote and cloud targets  | Local volumes and mounted filesystems (remote mounts marked estimated) | SMB, SharePoint, OneDrive, Google Drive, S3, Azure, MTP (Pro)       | Local volumes and GIO/GVfs mounts (SFTP, SMB, WebDAV) |
| Binary maturity & signing | Public beta; unsigned builds (`SHA256SUMS.txt` provided)               | Mature, code-signed Windows installers                              | Mature, distro-packaged native GTK application        |

### When to Choose Each Tool

- **Choose TreeSize** if you work on Windows and want the fastest possible
  scans on massive local NTFS volumes (via raw MFT parsing), code-signed
  installers, or enterprise reporting, duplicate search, scheduled scans, and
  cloud-bucket analysis in TreeSize Professional.
- **Choose GNOME Baobab** if you run Linux/GNOME and want a lightweight,
  distro-native GTK application with zero webview overhead and built-in GVfs
  remote-mount scanning for quick visual inspection.
- **Choose Pangkas Byte** if you want one open-source, MIT/Apache-2.0 desktop
  tool across macOS, Linux, and Windows that pairs a TreeSize-style Explorer and
  Baobab-style Rings/Treemap charts with explainable **Safe to clean** vs.
  **Review first** receipts, running-owner protection, and Trash-first batch
  cleanup with one-click restore.

## How It Works Internally

Pangkas Byte splits disk analysis into four bounded stages: **scan setup**,
**parallel filesystem walking**, **disk-backed SQLite storage**, and
**rule-based recommendation**. The Rust engine owns traversal, storage, and
deletion verification. The desktop UI reads bounded pages from SQLite so memory
use stays independent of filesystem size.

```mermaid
flowchart TD
    setup["1. Scan Setup (Hardware Profile, Mounts, Env, Live Owners)"]
    walk["2. Parallel Walker (Frontier, Work Stealing, OS Bulk Readers)"]
    fold["3. Fold and Classify (Hardlink Dedup, DFS State, Notability)"]
    store["4. SQLite Scan Store (Batched Writer, Normalized Rows, Indexes)"]
    ui["5. Workbench UI and Cleanup (Read Pool, Charts, Verified Trash)"]
    refresh{"6. Refresh <= 256 Unambiguous Paths?"}

    setup --> walk
    walk --> fold
    fold --> store
    store --> ui
    ui --> refresh
    refresh -->|"Yes: Atomic WAL Update"| store
    refresh -->|"No: Full Rescan"| walk
```

### Scanning Pipeline and Hardware Adaptation

Each scan starts by detecting host hardware (`src-tauri/src/scan/hardware.rs`),
mounted filesystems (`mounts.rs`), environment cache overrides, and live owner
processes (`classifier.rs`). The engine adapts worker concurrency, SQLite cache
budgets, and UI prewarming to the detected machine so both low-end spinning-disk
hosts and high-end NVMe workstations run cleanly:

| Host tier              | Walker threads (SSD / HDD) | Writer batch x channel | SQLite ingest cache & sorters | Read pool & cache   |
| ---------------------- | -------------------------- | ---------------------- | ----------------------------- | ------------------- |
| Low RAM (`<= 4 GiB`)   | Up to 4 / up to 2          | `512` x `4`            | `16 MiB`, `1` sorter          | `1` conn, `4 MiB`   |
| Standard (`4–16 GiB`)  | Up to 8 / up to 2          | `1,024` x `8`          | `32 MiB`, `1–4` sorters       | `2` conns, `8 MiB`  |
| High RAM (`>= 16 GiB`) | Up to 16 / up to 2         | `2,048` x `12`         | `128 MiB`, `2–8` sorters      | `4` conns, `16 MiB` |

- **Rotational and remote storage protection**: Linux inspects
  `/sys/dev/block/<major>:<minor>/queue/rotational`, macOS checks `statfs`
  (`MNT_LOCAL` and `apfs`), and Windows checks `GetDriveTypeW` (`DRIVE_REMOTE`
  and `DRIVE_CDROM`). Spinning disks and remote mounts clamp concurrency to at
  most `2` walker threads, `1` SQLite sorter thread, and `1` read connection to
  prevent seek storms.
- **Decoupled SQLite writer**: Worker threads send batched entry chunks across a
  bounded `mpsc` channel to one dedicated writer thread (`store.rs`). While the
  scan database is unpublished, SQLite uses `16 KiB` pages, `journal_mode=OFF`,
  `synchronous=OFF`, and `locking_mode=EXCLUSIVE` so each row pays one table
  write with no per-row index overhead.
- **Disk quota and fail-closed publication**: Before writing, the store enforces
  a free-space reserve (the larger of `5 GiB` or `2%` of the volume) and caps
  each store at `8 GiB`. Mandatory indexes build only after traversal finishes.
  Optional path-ordered indexes build inside SQLite savepoints that check both
  cancellation and quota, so the user can cancel during finalization and tight
  disks skip optional indexes cleanly. Deletion authorization activates only
  after final metadata publication marks the scan `complete`.
- **Adaptive UI prewarming**: When the frontend detects
  `hardwareConcurrency <= 4` or `deviceMemory <= 4 GiB`
  (`src/scanner/explorer-prewarm.ts`), Explorer reduces speculative folder
  prewarming from `4` folders to `1`, disables neighbor-page prewarming, and
  increases hover debounce from `140 ms` to `280 ms`.

### Filesystem Walking

The walker (`src-tauri/src/scan/walker.rs`, `mod.rs`, `fold.rs`) traverses the
target tree without opening file contents, so cloud placeholders never hydrate:

- **OS-native bulk directory listing**:
  - **macOS** calls `libc::getattrlistbulk` with a reusable thread-local
    `64 KiB` scratch buffer to read entry names, types, sizes, timestamps,
    device/inode identities, and flags in one kernel round trip per batch. At
    startup, `lib.rs` raises the `RLIMIT_NOFILE` soft limit up to `8192`.
    Unsupported synthetic or network mounts fall back automatically to
    `fs::read_dir`.
  - **Windows** opens directories with extended-length `\\?\` / `\\?\UNC\` path
    encoding (`authority.rs`) for long paths and calls
    `GetFileInformationByHandleEx(FileIdExtdDirectoryInfo)` with a reusable
    `64 KiB` scratch buffer and an exact 88-byte `WindowsBulkDirHeader`.
    Reparse points and directories fall back to `symlink_metadata` so NTFS
    `$FILE_NAME` directory timestamps are never stale.
  - **Linux and other Unix targets** iterate `fs::read_dir` with no-follow
    metadata (`lstat`).
- **Early handle release**: Every reader buffers up to `1,024` entries per
  directory and drops the OS directory handle as soon as EOF is reached, so deep
  explicit-stack DFS traversals do not accumulate open file descriptors.
- **Parallel frontier and dynamic work stealing**: The scanner expands a shallow
  frontier down to depth `3` (`PARALLEL_FRONTIER_DEPTH = 3`) to seed worker
  queues, then splits large subtrees dynamically up to depth `12`
  (`MAX_DYNAMIC_SPLIT_DEPTH = 12`) and `4,096` split nodes
  (`MAX_DYNAMIC_SPLIT_NODES = 4,096`) to eliminate tail latency from unbalanced
  trees such as `node_modules` or build directories.
- **Safety boundaries and gaps**: Every entry is inspected with no-follow
  metadata. Symlinks and junctions are never recursed into. Virtual or
  policy-excluded roots (such as `/System/Volumes`, `/Volumes`, `/dev`, `/home`,
  `/net`, and macOS cloud-sync roots `Library/CloudStorage` and
  `Library/Mobile Documents`) are skipped unless explicitly selected as the scan
  target. Remote or FUSE mounts are marked `estimated`. Per-entry permission or
  I/O errors record a `Gap` (never `0` bytes), keeping up to `10,000` individual
  gap entries (`MAX_KEPT_GAPS`) plus an overflow counter.
- **Bounded hardlink deduplication**: Multi-link Unix files deduplicate by
  `(device, inode)` so only the first link contributes to unique byte totals.
  `HardlinkCoordinator` tracks up to `131,072` identities in memory while
  queuing FIFO inserts to SQLite, then spills seamlessly to synchronous SQLite
  checks above the cap.
- **DFS state inheritance and notability folding**: Each directory frame computes
  and inherits `PreserveState`, `DirClassContext`, and policy/mount descendant
  flags down the DFS stack so inner files skip redundant prefix scans. A file
  crosses as a visible **notable item** only when its size reaches `large_bytes`,
  its age reaches `stale_secs`, or it sits under a category-preserved prefix.
  All other files fold into their parent directory's two recent-age bands and
  store normalized `(parent_id, name)` rows (`visible = 0`, `path = NULL`),
  cutting database size and index build time while keeping exact deletion
  authority metadata.

### Cleanup Recommendation and Classification

Recommendation logic uses one versioned rule pack (`src/domain/rule-pack-v1.json`)
embedded identically into both Rust (`src-tauri/src/scan/classifier.rs`) and
TypeScript (`src/domain/classifier.ts`). The rule is **"score proposes, vetoes
dispose"**:

```mermaid
flowchart TD
    entry["Observed Entry (Path, Size, Mtime, DirClassContext)"]
    pack["Rule Pack (rule-pack-v1.json, 21 Categories + Env Overrides)"]
    score["5 Additive Signals (Category, Location, Age, Ext, Size)"]
    veto["Hard Vetoes (Protected, Cloud-Sync, Traversal, Rating, Live Owner)"]
    flags["Independent Flags (Large >= 100 MiB, Stale >= 90 Days)"]
    gate{"Score >= 70 and Zero Vetoes?"}
    safe["Safe to clean (Trash or Opt-In Permanent)"]
    review["Review first (Trash Only)"]
    receipt["Item Receipt (Verdict, Points, Vetoes, Cost Line, Flags)"]

    entry --> pack
    pack --> score
    pack --> veto
    pack --> flags
    score --> gate
    veto --> gate
    gate -->|"Yes"| safe
    gate -->|"No"| review
    safe --> receipt
    review --> receipt
    flags --> receipt
```

- **21 built-in categories plus environment overrides**: The pack defines `12`
  `safe` categories (such as npm, Yarn, Bun, pip, uv, Cargo registry, Go build,
  Homebrew, Xcode DerivedData, Chromium/Firefox caches, and thumbnails), `7`
  `caution` categories (such as pnpm store, Cargo Git checkouts, Go module
  cache, Gradle, Maven, Xcode Archives, and crash reports), and `2` `risky`
  categories (iOS simulators and Android AVDs). At scan start,
  `RuntimeClassifierConfig` resolves host environment variables
  (`NPM_CONFIG_CACHE`, `PIP_CACHE_DIR`, `UV_CACHE_DIR`, `BUN_INSTALL_CACHE_DIR`,
  `HOMEBREW_CACHE`, `GOCACHE`, `GOMODCACHE`/`GOPATH`, `CARGO_HOME`,
  `GRADLE_USER_HOME`, `XDG_CACHE_HOME`, `TMPDIR`, `TEMP`, `TMP`) and persists
  them into `scan_meta` so ingest indexes, receipts, and cleanup checks match.
- **Additive scoring (`promotionThreshold = 70`)**:
  - A `safe` category earns `+50` (category) and `+25` (cache location) for a
    base score of `75`, so it promotes to **Safe to clean** unless a veto fires.
  - An uncategorized file inside a known temp or cache folder (`/tmp`,
    `~/Library/Caches`, `~/.cache`, `AppData/Local/Temp`, or env temp/cache
    overrides) starts at `+25` and can reach `70+` only through a combination of
    file age (up to `+20` at `30` days), regenerable extension (`+20`), and size
    boost (up to `+10` at `large_bytes`).
  - Files outside known categories and cache locations can earn at most `+20`
    from age and never promote to **Safe to clean**.
- **Hard vetoes**: Any item with a `caution` or `risky` rating, parent traversal
  (`..`), a protected system path (`/System`, `/usr`, `/etc`, `/Windows`,
  `/Program Files`, etc.), a protected personal/profile folder (`Documents`,
  `Desktop`, `Pictures`, `Library/Application Support`, `.config`,
  `AppData/Roaming`, etc.), a cloud-sync root (`Dropbox`, `Google Drive`,
  `OneDrive`, `iCloud Drive`, `Library/CloudStorage`, `Library/Mobile Documents`),
  or a live running owner process snapshotted at scan start is forced to
  **Review first**.
- **Independent flags and receipts**: **Large** (default `100 MiB`) and
  **Stale** (default `90` days) highlight space hogs without ever making an item
  safe to clean. During ingest, the walker computes compact indexed flags via
  `DirClassContext` (verified for parity against full path evaluation); on user
  inspection, the store generates the complete receipt with point breakdown,
  veto reasons, and category deletion cost line.

> [!NOTE]
> **Safe to clean** is an explainable rule-based recommendation, not a guarantee
> against data loss or offline rebuild cost. Always verify the selected paths in
> the cleanup review screen before confirming, especially before using opt-in
> permanent deletion.

### Querying, Safe Cleanup, and Incremental Refresh

- **Indexed queries and subtree masks**: Every directory row stores a propagated
  `subtree_mask` bitmask covering child presence, `Safe`, `Review`, `Large`, and
  `Stale` descendants. Explorer tree windows, flat filtered lists, Rings/Treemap
  layouts, and cleanup review chunks query through `ScanResultStorePool` in
  bounded `100`-item pages without loading the full scan into RAM.
- **Scan-authorized cleanup**: Before moving any item to Trash (or performing
  opt-in permanent deletion on an all-safe batch), the deletion engine
  (`src-tauri/src/deletion/mod.rs`) verifies path containment, re-checks stored
  metadata identity (size, timestamps, inode/file ID) to catch external
  replacement, skips live running owner processes, processes work in bounded
  `100`-item windows, and writes a local restore manifest.
- **Incremental subtree refresh**: After a confirmed cleanup or restore touches
  up to `256` paths (`MAX_INCREMENTAL_REFRESH_PATHS`), `refresh_scan_subtrees`
  (`src-tauri/src/scan/refresh.rs`) updates only the mutated entries, ancestor
  directory rollups, `subtree_mask` values, and summary counters inside one
  atomic SQLite WAL transaction, then checkpoints back to `DELETE` mode. If any
  ambiguity appears (more than `256` paths, store clock drift beyond `1` hour,
  hardlinks, changed runtime overrides or running owners, partial failures, or
  mount/incomplete coverage), it rolls back cleanly and triggers a full rescan.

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
# Builds unsigned by default and requires no Apple Developer account or certificates.
bun run desktop:build
```

### Local Mac App Store Packaging (Maintainers Only)

Standard source builds (`bun run desktop:dev` and `bun run desktop:build`) are
unsigned, non-sandboxed, and require no Apple account because signing identities,
entitlements, and provisioning profiles are never placed in
`src-tauri/tauri.conf.json`. Maintainers with an Apple Developer account can
build a signed, sandboxed Mac App Store `.pkg` locally using the opt-in
`app-store` Cargo feature and gitignored `*.local.*` config files:

```sh
APPLE_TEAM_ID="YOURTEAMID" \
APPLE_SIGNING_IDENTITY="Apple Distribution: Your Name (YOURTEAMID)" \
APPLE_INSTALLER_IDENTITY="3rd Party Mac Developer Installer: Your Name (YOURTEAMID)" \
APPLE_PROVISIONING_PROFILE="/path/to/embedded.provisionprofile" \
  bun run desktop:build:appstore
```

Pass `APPLE_BUNDLE_VERSION="<build-number>"` to override `CFBundleVersion` for
App Store Connect re-uploads, or append `-- --dry-run` to generate and inspect
the gitignored `src-tauri/Entitlements.local.plist` and
`src-tauri/tauri.appstore.local.conf.json` files without compiling.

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

## Credits and Inspiration

Pangkas Byte's interface and workflow draw direct inspiration from two classic
disk-usage utilities:

- **[TreeSize](https://www.jam-software.com/treesize)** (JAM Software) for the
  parent-first, largest-first directory Explorer table, inline size-share bars,
  and compact disk-utility command bar.
- **[GNOME Disk Usage Analyzer (Baobab)](https://apps.gnome.org/Baobab/)**
  ([source on GNOME GitLab](https://gitlab.gnome.org/GNOME/baobab)) for the
  concentric **Rings Chart** paired with a **Treemap Chart** switcher and clean
  visual hierarchy.

Pangkas Byte is an independent clean-room open-source implementation and is not
affiliated with, endorsed by, or derived from code belonging to JAM Software or
the GNOME Project.

## License and Branding

Code in this repository is dual-licensed under **MIT OR Apache-2.0**
([LICENSE-MIT](LICENSE-MIT) / [LICENSE-APACHE](LICENSE-APACHE)), copyright
Pangkas Byte Contributors.

The **Pangkas Byte** name and brand artwork under `src/assets/brand/` and
`src-tauri/icons/` are **not** included in the code license. Forks may not reuse
them in ways that imply official endorsement.
