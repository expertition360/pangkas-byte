import { act } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, describe, expect, it } from 'vitest'
import {
  AppBlockingProvider,
  createAppActivityRegistry,
  isFocusableRestoreTarget,
  useAppBlockingActivity,
  type AppActivity,
} from './app-blocking-loader'

function ActivityProbe({
  activities,
}: Readonly<{ activities: ReadonlyArray<AppActivity> }>) {
  useAppBlockingActivity(activities[0] ?? null)
  useAppBlockingActivity(activities[1] ?? null)
  return (
    <main tabIndex={-1}>
      <button type="button">Background action</button>
    </main>
  )
}

let root: Root | null = null
let container: HTMLDivElement | null = null

afterEach(() => {
  if (root !== null) act(() => root?.unmount())
  root = null
  container?.remove()
  container = null
  document.body.style.overflow = ''
  document.body.style.paddingRight = ''
  delete document.body.dataset.appBlocked
})

describe('app activity registry', () => {
  it('keeps overlapping work until every key is cleared', () => {
    const registry = createAppActivityRegistry()
    const listener = () => undefined
    const unsubscribe = registry.subscribe(listener)
    registry.set({ key: 'scan', label: 'Scanning' })
    registry.set({ key: 'refresh', label: 'Refreshing' })

    expect(registry.getSnapshot().map((activity) => activity.key)).toEqual([
      'scan',
      'refresh',
    ])
    registry.clear('scan')
    expect(registry.getSnapshot().map((activity) => activity.key)).toEqual([
      'refresh',
    ])
    registry.clear('refresh')
    expect(registry.getSnapshot()).toEqual([])
    unsubscribe()
  })
})

describe('blocking loader', () => {
  function render(activities: ReadonlyArray<AppActivity>): HTMLDivElement {
    container = document.createElement('div')
    document.body.append(container)
    root = createRoot(container)
    act(() =>
      root?.render(
        <AppBlockingProvider>
          <ActivityProbe activities={activities} />
        </AppBlockingProvider>,
      ),
    )
    return container
  }

  it('blocks, reports errors, traps Escape, and stays open for overlap', () => {
    const view = render([
      {
        key: 'cleanup',
        label: 'Moving items to Trash',
        error: 'The cleanup is still being confirmed.',
      },
      { key: 'refresh', label: 'Refreshing results' },
    ])
    const dialog = view.querySelector('[data-testid="app-blocking-loader"]')
    expect(dialog).not.toBeNull()
    expect(view.querySelector('[role="alert"]')?.textContent).toContain(
      'still being confirmed',
    )
    expect(document.body.dataset.appBlocked).toBe('true')
    expect(
      view.querySelector('.app-shell-content')?.getAttribute('aria-hidden'),
    ).toBe('true')

    dialog?.dispatchEvent(
      new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }),
    )
    expect(view.querySelector('[data-testid="app-blocking-loader"]')).not.toBe(
      null,
    )
  })

  it('restores focus and body scrolling when work unmounts', () => {
    const view = render([{ key: 'page', label: 'Loading results' }])
    const backgroundAction = view.querySelector('button')
    expect(document.activeElement).toBe(view.querySelector('[role="dialog"]'))

    act(() =>
      root?.render(
        <AppBlockingProvider>
          <ActivityProbe activities={[]} />
        </AppBlockingProvider>,
      ),
    )
    backgroundAction?.focus()
    expect(view.querySelector('[data-testid="app-blocking-loader"]')).toBeNull()
    expect(document.body.dataset.appBlocked).toBeUndefined()
  })

  it('falls back when the saved focus target is disconnected', () => {
    const view = render([])
    const detached = document.createElement('button')
    document.body.append(detached)
    detached.focus()

    act(() =>
      root?.render(
        <AppBlockingProvider>
          <ActivityProbe
            activities={[{ key: 'page', label: 'Loading results' }]}
          />
        </AppBlockingProvider>,
      ),
    )
    detached.remove()

    act(() =>
      root?.render(
        <AppBlockingProvider>
          <ActivityProbe activities={[]} />
        </AppBlockingProvider>,
      ),
    )

    expect(document.activeElement).toBe(view.querySelector('main'))
  })

  it('rejects hidden and inert focus targets', () => {
    const wrapper = document.createElement('div')
    wrapper.hidden = true
    const hiddenButton = document.createElement('button')
    wrapper.append(hiddenButton)
    document.body.append(wrapper)
    expect(isFocusableRestoreTarget(hiddenButton)).toBe(false)

    wrapper.hidden = false
    wrapper.setAttribute('inert', '')
    expect(isFocusableRestoreTarget(hiddenButton)).toBe(false)
    wrapper.remove()
  })

  it('keeps focus inside the loader when scanning loses its cancel action', () => {
    const view = render([
      {
        key: 'scan',
        label: 'Scanning',
        action: { label: 'Cancel scan', onClick: () => undefined },
      },
    ])
    const cancel = view.querySelector('.pb-app-blocking-action')
    expect(document.activeElement).toBe(cancel)

    act(() =>
      root?.render(
        <AppBlockingProvider>
          <ActivityProbe
            activities={[{ key: 'scan', label: 'Preparing results' }]}
          />
        </AppBlockingProvider>,
      ),
    )

    expect(cancel?.isConnected).toBe(false)
    expect(document.activeElement).toBe(view.querySelector('[role="dialog"]'))
    expect(document.body.dataset.appBlocked).toBe('true')
  })
})
