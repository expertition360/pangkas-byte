import { describe, expect, it, vi } from 'vitest'
import { EXPERTITION360_URL, openExternalUrl } from './opener-adapter'

describe('external URL opener adapter', () => {
  it('invokes the allowlisted Tauri command when running in the desktop shell', async () => {
    const invokeCommand = vi.fn(async () => undefined)
    const openWindow = vi.fn()

    const opened = await openExternalUrl(EXPERTITION360_URL, {
      isDesktop: () => true,
      invokeCommand,
      openWindow,
    })

    expect(opened).toBe(true)
    expect(invokeCommand).toHaveBeenCalledTimes(1)
    expect(invokeCommand).toHaveBeenCalledWith('open_external_url', {
      url: EXPERTITION360_URL,
    })
    expect(openWindow).not.toHaveBeenCalled()
  })

  it('opens in a new safe browser tab when running outside the desktop shell', async () => {
    const invokeCommand = vi.fn(async () => undefined)
    const openWindow = vi.fn()

    const opened = await openExternalUrl(EXPERTITION360_URL, {
      isDesktop: () => false,
      invokeCommand,
      openWindow,
    })

    expect(opened).toBe(true)
    expect(openWindow).toHaveBeenCalledWith(
      EXPERTITION360_URL,
      '_blank',
      'noopener,noreferrer',
    )
    expect(invokeCommand).not.toHaveBeenCalled()
  })

  it('returns false without rejecting when the desktop boundary fails', async () => {
    const invokeCommand = vi.fn(async () => {
      throw new Error('launcher unavailable')
    })

    const opened = await openExternalUrl(EXPERTITION360_URL, {
      isDesktop: () => true,
      invokeCommand,
    })

    expect(opened).toBe(false)
    expect(invokeCommand).toHaveBeenCalledTimes(1)
  })
})
