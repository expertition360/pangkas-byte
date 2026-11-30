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

## How It Works Internally

Pangkas Byte splits disk analysis into four bounded stages: **scan setup**,
**parallel filesystem walking**, **disk-backed SQLite storage**, and
**rule-based recommendation**. The Rust engine owns traversal, storage, and
deletion verification. The desktop UI reads bounded pages from SQLite so memory
use stays independent of filesystem size.

```mermaid
flowchart TD
    subgraph setup["1. Scan Setup"]
        target["Target Path and Settings (large_bytes, stale_secs)"]
        hw["Hardware Profile (CPU Cores, RAM, Storage Kind)"]
        env["Runtime Classifier Config (Env Overrides + Live Running Owners)"]
        mounts["OS Mount Table and Policy Exclusions"]
    end

    subgraph walk["2. Parallel Walking and Folding (Rust)"]
        frontier["Shallow Frontier Expansion (Depth <= 3)"]
        pool["Adaptive Worker Pool + Work Stealing (Split Depth <= 12)"]
        bulk["OS Bulk Directory Reader (getattrlistbulk / FileIdExtdDirectoryInfo / read_dir)"]
        dedup["Hardlink Coordinator (131,072 In-Memory Cap -> SQLite Spill)"]
        fold["DFS State Inheritance + Notability Folding + Inline Classification"]
    end

    subgraph store["3. Disk-Backed Scan Store (SQLite)"]
        chan["Bounded Channel (Batched Entries)"]
        writer["Single SQLite Writer Thread (16 KiB Pages, Disk Quota Guard)"]
        tables["Normalized entries Table + subtree_mask + gaps + hardlinks"]
        indexes["Post-Ingest Mandatory and Cancellable Optional Indexes"]
    end

    subgraph query["4. Queries, Safe Cleanup, and Refresh"]
        readpool["Read-Only Connection Pool (Explorer, Rings, Treemap, Review)"]
        ui["Desktop Workbench UI (Adaptive Prewarming)"]
        cleanup["Authorized Cleanup Engine (Metadata Verification + Trash Manifest)"]
        refresh["Incremental Subtree Refresh (<= 256 Paths) or Full Rescan Fallback"]
    end

    target --> frontier
    hw --> pool
    hw --> writer
    hw --> readpool
    env --> fold
    mounts --> frontier
    mounts --> pool

    frontier --> pool
    pool --> bulk
    bulk --> dedup
    dedup --> fold
    fold --> chan
    chan --> writer
    writer --> tables
    tables --> indexes

    indexes --> readpool
    readpool --> ui
    ui --> cleanup
    cleanup --> refresh
    refresh -->|"Atomic WAL Transaction"| tables
    refresh -->|"Ambiguous Change"| frontier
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
    input["Observed Entry (Path, Logical Bytes, Mtime, DirClassContext)"]
    pack["Embedded Rule Pack (rule-pack-v1.json, 21 Categories) + Env Overrides"]

    subgraph signals["Additive Score Signals (Promotion Threshold = 70)"]
        s1["Category Match: +50 (Safe or Caution only)"]
        s2["Location: +25 Temp/Cache, -25 User Content"]
        s3["File Age: 0 to +20 (Linear Saturation at 30 Days)"]
        s4["Extension Family in Cache/Temp: +20 (.tmp, .temp, .cache, .log, .bak, .old, .part)"]
        s5["Size Boost in Cache/Temp: 0 to +10 (Scaled to large_bytes)"]
        sum["Total Score"]
    end

    subgraph vetoes["Hard Veto Gates (Always Force Review First)"]
        v1["Caution or Risky Category Rating"]
        v2["Protected System, Personal, Profile, or Cloud-Sync Path"]
        v3["Parent-Directory Traversal (..)"]
        v4["Live Owning Process Running at Scan Start"]
    end

    subgraph flags["Independent Discovery Flags"]
        fl["Large (Bytes >= large_bytes, Default 100 MiB)"]
        fs["Stale (Age >= stale_secs, Default 90 Days)"]
    end

    gate{"Score >= 70 and Zero Vetoes?"}
    safe["Verdict: Safe to clean (Trash or Opt-In Permanent)"]
    review["Verdict: Review first (Trash Only)"]
    receipt["Receipt: Score + Signal Details + Veto Reasons + Cost Line + Flags"]

    input --> pack
    pack --> s1
    pack --> s2
    input --> s3
    input --> s4
    input --> s5
    s1 --> sum
    s2 --> sum
    s3 --> sum
    s4 --> sum
    s5 --> sum

    pack --> v1
    pack --> v2
    input --> v3
    pack --> v4

    input --> fl
    input --> fs

    sum --> gate
    v1 --> gate
    v2 --> gate
    v3 --> gate
    v4 --> gate

    gate -->|"Yes"| safe
    gate -->|"No"| review
    safe --> receipt
    review --> receipt
    fl --> receipt
    fs --> receipt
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
