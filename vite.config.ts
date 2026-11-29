import { tanstackStart } from '@tanstack/react-start/plugin/vite'
import viteReact from '@vitejs/plugin-react'
import { nitro } from 'nitro/vite'
import { defineConfig } from 'vite'

const isTauriBuild = process.env.TAURI_BUILD === 'true'

export default defineConfig({
  resolve: {
    tsconfigPaths: true,
    dedupe: ['react', 'react-dom'],
  },
  server: {
    port: 3000,
    strictPort: true,
    watch: {
      ignored: ['**/src-tauri/**', '**/tests/e2e/**', '**/*.md', '**/*.mdx'],
    },
  },
  plugins: [
    tanstackStart({
      spa: {
        enabled: isTauriBuild,
      },
    }),
    nitro({ preset: isTauriBuild ? 'node-server' : 'bun' }),
    viteReact(),
  ],
})
