import { Effect } from 'effect'
import { describe, expect, it, vi } from 'vitest'
import { hasSandboxGrant, registerSandboxGrant } from './dialog-adapter'
import { ScanAdapterError } from './scan-adapter'

describe('macOS App Sandbox folder grants', () => {
  it('matches exact roots, descendants, and root volume without false sibling prefix matches', () => {
    expect(hasSandboxGrant('/Users/demo', [])).toBe(false)
    expect(hasSandboxGrant('/Users/demo', ['/Users/demo'])).toBe(true)
    expect(hasSandboxGrant('/Users/demo/Projects', ['/Users/demo/'])).toBe(true)
    expect(hasSandboxGrant('/Users/DEMO/Projects', ['/Users/demo'])).toBe(true)
    expect(hasSandboxGrant('/Users/demo2', ['/Users/demo'])).toBe(false)
    expect(hasSandboxGrant('/Volumes/Data/Build', ['/'])).toBe(true)
  })

  it('registers a sandbox grant through the Tauri command boundary and validates the response', async () => {
    const invoke = vi.fn()
    invoke.mockResolvedValue(['/Users/demo'])
    const roots = await Effect.runPromise(
      registerSandboxGrant('/Users/demo', invoke),
    )

    expect(roots).toEqual(['/Users/demo'])
    expect(invoke).toHaveBeenCalledWith('register_sandbox_grant', {
      path: '/Users/demo',
    })

    const badInvoke = vi.fn()
    badInvoke.mockResolvedValue({ not: 'an-array' })
    await expect(
      Effect.runPromise(registerSandboxGrant('/Users/demo', badInvoke)),
    ).rejects.toBeInstanceOf(ScanAdapterError)
  })
})
