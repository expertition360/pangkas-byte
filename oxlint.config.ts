import { defineConfig } from 'oxlint'

export default defineConfig({
  ignorePatterns: [
    '.output/**',
    '.playwright/**',
    '.tanstack/**',
    'docs/dist/**',
    'node_modules/**',
    'playwright-report/**',
    'src/routeTree.gen.ts',
    'src-tauri/target/**',
    'test-results/**',
  ],
})
