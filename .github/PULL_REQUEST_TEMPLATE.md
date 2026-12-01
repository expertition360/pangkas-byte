## Summary

<!-- Describe what changed and why. -->

## Safety & Verification Checklist

- [ ] `bun run check`
- [ ] `bun run lint`
- [ ] `bun run test`
- [ ] `bun run build` and `bun run docs:build` (when web/docs outputs changed)
- [ ] `bun run verify:rust` (when `src-tauri/` changed)
- [ ] `bun run test:e2e` (when UI or scan/cleanup flows changed)
- [ ] If `src/domain/rule-pack-v1.json` changed, TypeScript and Rust classifiers
      remain aligned with positive and protected-zone tests.
- [ ] If Playwright E2E specs changed, matching Gherkin scenarios under
      `tests/e2e/specs/` were updated first.
