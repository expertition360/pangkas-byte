# Security Policy

Pangkas Byte is a local desktop utility that inspects and deletes files on your
computer. Safety bugs in path classification, protected-zone enforcement,
symlink handling, or deletion authority are treated as security issues.

## Safety Boundaries

- Scans and cleanup actions run locally on your machine. No file paths or file
  contents are uploaded.
- Deletions go to the operating system Trash first by default and write a local
  manifest for one-click restore until Trash is emptied.
- Items marked **Review first** cannot be permanently deleted.
- Protected operating system directories, personal content roots, application
  profile roots, cloud-sync roots, and paths containing `..` traversal segments
  are vetoed on both the TypeScript and Rust classification paths.

## Reporting a Vulnerability

Please report security vulnerabilities or dangerous false-safe classification
rules privately rather than opening a public issue:

1. Use GitHub's **Report a vulnerability** button on the repository's **Security**
   tab (GitHub Private Vulnerability Reporting), or email the project maintainer
   at `javentira.lienata@expertition360.com` if Private Vulnerability Reporting
   is unavailable.
2. Include the operating system, Pangkas Byte version, the affected path shape
   (with personal names redacted), and the item receipt details if applicable.

Do not include personal credentials, private keys, or sensitive filenames in
reports.

## Known Upstream Dependency Advisories

- **Linux GTK3 transitive `glib` (`RUSTSEC-2024-0429` / `GHSA-wrw7-89jp-8q8g`)**:
  On Linux only, Tauri v2's `gtk`/`webkit2gtk` bindings currently pull
  `glib 0.18.5`. Pangkas Byte does not call `glib::VariantStrIter`, and macOS
  and Windows builds do not compile `glib`. This advisory is tracked and will be
  resolved as soon as the upstream Tauri Linux bindings move to `glib >= 0.20`.
- **Unsigned Beta Binaries**: Prebuilt `v0.1.x` binaries are unsigned. Verify
  every downloaded archive against `SHA256SUMS.txt` on the GitHub Release before
  running it.
