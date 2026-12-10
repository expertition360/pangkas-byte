import { act } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { DEFAULT_SETTINGS, type UserSettings } from '../domain/gateway'
import { PickScreen } from './pick-screen'

let root: Root | null = null
let container: HTMLDivElement | null = null

afterEach(() => {
  if (root !== null) act(() => root?.unmount())
  root = null
  container?.remove()
  container = null
})

function setInputValue(input: HTMLInputElement, value: string): void {
  const descriptor = Object.getOwnPropertyDescriptor(
    HTMLInputElement.prototype,
    'value',
  )
  descriptor?.set?.call(input, value)
  input.dispatchEvent(new Event('input', { bubbles: true }))
}

describe('PickScreen advanced thresholds', () => {
  it('keeps an empty draft while typing and normalizes cleanly on blur without snapping mid-edit', () => {
    const onAdvancedChange = vi.fn()
    let currentSettings: UserSettings = { ...DEFAULT_SETTINGS }

    container = document.createElement('div')
    document.body.append(container)
    root = createRoot(container)

    const renderWith = (settings: UserSettings): void => {
      act(() =>
        root?.render(
          <PickScreen
            isDesktop={true}
            selected="home"
            onSelect={() => undefined}
            target="/Users/demo"
            displayTarget="/Users/demo"
            homePath="/Users/demo"
            pickerPending={null}
            onPickTarget={() => undefined}
            onStart={() => undefined}
            settings={settings}
            settingsStatus="idle"
            settingsError={null}
            onApplyPreset={() => undefined}
            onAdvancedChange={(patch) => {
              onAdvancedChange(patch)
              currentSettings = { ...currentSettings, ...patch }
              renderWith(currentSettings)
            }}
          />,
        ),
      )
    }

    renderWith(currentSettings)

    const staleInput =
      container.querySelector<HTMLInputElement>('#pb-stale-days')
    expect(staleInput).not.toBeNull()
    expect(staleInput?.value).toBe('90')

    // Clearing the field mid-typing must not snap back to 90 or commit invalid settings.
    act(() => {
      if (staleInput !== null) setInputValue(staleInput, '')
    })
    expect(staleInput?.value).toBe('')
    expect(staleInput?.getAttribute('aria-invalid')).toBe('true')
    expect(onAdvancedChange).not.toHaveBeenCalled()

    // Typing a valid bound commits cleanly.
    act(() => {
      if (staleInput !== null) setInputValue(staleInput, '45')
    })
    expect(staleInput?.value).toBe('45')
    expect(staleInput?.getAttribute('aria-invalid')).toBeNull()
    expect(onAdvancedChange).toHaveBeenCalledWith({ staleDays: 45 })

    // Out-of-range values show validation feedback and revert on blur.
    act(() => {
      if (staleInput !== null) setInputValue(staleInput, '99999')
    })
    expect(staleInput?.value).toBe('99999')
    expect(staleInput?.getAttribute('aria-invalid')).toBe('true')
    expect(onAdvancedChange).toHaveBeenCalledTimes(1)

    act(() => {
      staleInput?.focus()
      staleInput?.blur()
    })
    expect(staleInput?.value).toBe('45')
    expect(staleInput?.getAttribute('aria-invalid')).toBeNull()
  })

  it('shows sandbox folder-permission guidance instead of Full Disk Access copy in sandboxed builds', () => {
    container = document.createElement('div')
    document.body.append(container)
    root = createRoot(container)

    act(() =>
      root?.render(
        <PickScreen
          isDesktop={true}
          sandboxed={true}
          homeNeedsGrant={true}
          selected="home"
          onSelect={() => undefined}
          target="/Users/demo"
          displayTarget="/Users/demo"
          homePath="/Users/demo"
          pickerPending={null}
          onPickTarget={() => undefined}
          onStart={() => undefined}
          settings={{ ...DEFAULT_SETTINGS }}
          settingsStatus="idle"
          settingsError={null}
          onApplyPreset={() => undefined}
          onAdvancedChange={() => undefined}
        />,
      ),
    )

    expect(container.textContent).toContain('grant folder access on scan')
    expect(container.textContent).toContain('grant read/write access')
    expect(container.textContent).not.toContain('Full Disk Access')
  })
})
