import { assert, describe, it } from '@effect/vitest'
import { buildServerCommand, describeServerCommand } from './server'

describe('managed E2E server', () => {
  it('builds a strict development server command', () => {
    const command = buildServerCommand('development', 3100)

    assert.strictEqual(
      describeServerCommand(command),
      'bunx vite dev --port 3100 --strictPort',
    )
  })

  it('builds a production server command', () => {
    const command = buildServerCommand('production', 3100)

    assert.strictEqual(
      describeServerCommand(command),
      'bun .output/server/index.mjs',
    )
  })
})
