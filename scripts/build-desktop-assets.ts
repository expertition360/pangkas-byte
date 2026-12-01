import { spawnSync } from 'node:child_process'
import { copyFile, mkdir } from 'node:fs/promises'
import { dirname } from 'node:path'

const result = spawnSync(process.execPath, ['x', 'vite', 'build'], {
  env: { ...process.env, TAURI_BUILD: 'true' },
  stdio: 'inherit',
})

if (result.error !== undefined) {
  throw result.error
}

if (result.status !== 0) {
  process.exit(result.status ?? 1)
}

const shellPath = '.output/public/_shell.html'
const indexPath = '.output/public/index.html'

await mkdir(dirname(indexPath), { recursive: true })
await copyFile(shellPath, indexPath)

console.info(`Prepared Tauri entry asset: ${indexPath}`)
