# Contributing to Pangkas Byte

Thank you for helping improve Pangkas Byte.

## Prerequisites

- **Bun** 1.3 or newer
- **Rust** 1.90 or newer (via `rustup`, with `rustfmt` and `clippy`)
- **Platform webview dependencies**:
  - **macOS**: Xcode Command Line Tools (`xcode-select --install`)
  - **Linux (Debian / Ubuntu)**:
    `sudo apt install libwebkit2gtk-4.1-dev libgtk-3-dev libayatana-appindicator3-dev librsvg2-dev build-essential pkg-config`
  - **Windows**: Visual Studio C++ Build Tools and Microsoft Edge WebView2

## Local Setup

```sh
bun install
bunx playwright install chromium
```

## Verification Before Opening a Pull Request

Run the full check suite from the repository root:

```sh
bun run check
bun run lint
bun run test
bun run build
bun run docs:build
bun run test:e2e
cargo fmt --manifest-path src-tauri/Cargo.toml --check
cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings
cargo test --manifest-path src-tauri/Cargo.toml
```

## Rules for Specific Areas

- **TypeScript compiler**: Use `bun run typecheck` or `bun run check`
  (`@typescript/native` / TypeScript 7). Do not use bare `tsc`.
- **Rule pack changes (`src/domain/rule-pack-v1.json`)**: Every rule addition or
  classification change must include unit test fixtures covering both the
  positive match and any adjacent user-data path that must stay protected. Keep
  TypeScript (`src/domain/classifier.ts`) and Rust
  (`src-tauri/src/scan/classifier.rs`) classification behavior aligned.
- **Playwright E2E tests (`tests/e2e/tests/**/*.spec.ts`)**: Update the matching
  Gherkin contract under `tests/e2e/specs/` before changing test behavior.
- **Desktop and web compatibility**: Keep desktop routes free of required server
  functions and Node-only imports; place platform capabilities behind explicit
  adapters.
- **Unsigned open-source builds and Mac App Store isolation**: Keep
  `src-tauri/tauri.conf.json` free of Apple Team IDs, signing identities,
  entitlements, and provisioning profiles so contributors can run
  `bun run desktop:dev` and `bun run desktop:build` without an Apple Developer
  account. Put Mac App Store signing overrides only in gitignored local files
  (`*.local.conf.json`, `*.local.plist`, `*.provisionprofile`). When you change
  macOS platform, process-probe, or sandbox code, also run:
  ```sh
  cargo clippy --manifest-path src-tauri/Cargo.toml --features app-store --all-targets -- -D warnings
  cargo test --manifest-path src-tauri/Cargo.toml --features app-store
  ```

## Maintainer

Pangkas Byte is maintained by Javent (`javentira.lienata@expertition360.com`).
Please follow [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md) in all issues, pull
requests, and discussions.

## Licensing

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in Pangkas Byte is dual-licensed under **MIT OR Apache-2.0**,
matching `LICENSE-MIT` and `LICENSE-APACHE`.
