import { act } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { ScanningScreen, type ScanActivity } from './scanning-screen'

const NON_CANCELLABLE_POSTWALK_PHASES = [
  'decoding',
  'classifying',
  'preparing',
] as const

const REMOVED_STAGE_LABELS = [
  'Finalizing scan',
  'Reading results',
  'Checking cleanup rules',
  'Preparing results',
]

let root: Root | null = null
let container: HTMLDivElement | null = null

afterEach(() => {
  if (root !== null) act(() => root?.unmount())
  root = null
  container?.remove()
  container = null
  vi.useRealTimers()
})

function scanActivity(overrides: Partial<ScanActivity> = {}): ScanActivity {
  return {
    entriesSeen: 412_908,
    bytesSeen: 200 * 1024 * 1024,
    currentDir: '/Users/demo/Library',
    phase: 'walking',
    ...overrides,
  }
}

interface ScanningScreenView {
  container: HTMLDivElement
  rerender: (progress: Partial<ScanActivity>) => void
}

function renderScreen(props: {
  progress?: Partial<ScanActivity>
  cancelRequested?: boolean
  error?: string | null
  onCancel?: () => void
}): ScanningScreenView {
  const element = (progress: Partial<ScanActivity>) => (
    <ScanningScreen
      progress={scanActivity(progress)}
      cancelRequested={props.cancelRequested ?? false}
      error={props.error ?? null}
      onCancel={props.onCancel ?? (() => undefined)}
    />
  )
  const elementContainer = document.createElement('div')
  document.body.append(elementContainer)
  container = elementContainer
  root = createRoot(elementContainer)
  act(() => root?.render(element(props.progress ?? {})))
  return {
    container: elementContainer,
    rerender: (progress) => act(() => root?.render(element(progress))),
  }
}

describe('ScanningScreen', () => {
  it('shows the live walk status, path, counts, elapsed time, and Cancel without a stage checklist', () => {
    const onCancel = vi.fn()
    const view = renderScreen({ onCancel })
    const text = view.container.textContent ?? ''

    expect(text).toContain('Walking files')
    expect(text).toContain('Reading folders and measuring files.')
    expect(text).toContain('/Users/demo/Library')
    expect(text).toContain('412,908')
    expect(text).toContain('200 MB')
    expect(text).toContain('0:00')
    expect(
      view.container.querySelector('[data-testid="scan-progress-fill"]'),
    ).not.toBeNull()
    expect(view.container.querySelector('.pb-stage-list')).toBeNull()
    expect(
      view.container.querySelector('ol[aria-label="Scan progress stages"]'),
    ).toBeNull()
    for (const label of REMOVED_STAGE_LABELS) {
      expect(text).not.toContain(label)
    }

    const cancel = view.container.querySelector('button')
    expect(cancel?.textContent).toBe('Cancel and keep partial results')
    expect(cancel?.disabled).toBe(false)
    act(() => cancel?.click())
    expect(onCancel).toHaveBeenCalledTimes(1)
  })

  it('maps the finalizing phase to one finishing status while keeping Cancel enabled', () => {
    const onCancel = vi.fn()
    const view = renderScreen({
      progress: { phase: 'finalizing' },
      onCancel,
    })
    const text = view.container.textContent ?? ''

    expect(text.match(/Finishing scan…/g)).toHaveLength(1)
    expect(text).toContain('Preparing the results for Explorer.')
    expect(text).toContain('Finished walking /Users/demo/Library')
    expect(text).not.toContain('Walking files')
    expect(view.container.querySelector('.pb-stage-list')).toBeNull()
    for (const label of REMOVED_STAGE_LABELS) {
      expect(text).not.toContain(label)
    }

    const button = view.container.querySelector('button')
    expect(button?.textContent).toBe('Cancel and keep partial results')
    expect(button?.disabled).toBe(false)
    act(() => button?.click())
    expect(onCancel).toHaveBeenCalledTimes(1)
  })

  for (const phase of NON_CANCELLABLE_POSTWALK_PHASES) {
    it(`maps the ${phase} phase to one finishing status with Cancel disabled`, () => {
      const view = renderScreen({ progress: { phase } })
      const text = view.container.textContent ?? ''

      expect(text.match(/Finishing scan…/g)).toHaveLength(1)
      expect(text).toContain('Preparing the results for Explorer.')
      expect(text).toContain('Finished walking /Users/demo/Library')
      expect(text).not.toContain('Walking files')
      expect(view.container.querySelector('.pb-stage-list')).toBeNull()
      for (const label of REMOVED_STAGE_LABELS) {
        expect(text).not.toContain(label)
      }

      const button = view.container.querySelector('button')
      expect(button?.textContent).toBe('File walk complete')
      expect(button?.disabled).toBe(true)
    })
  }

  it('switches to the finishing status immediately when the walk completes', () => {
    const view = renderScreen({ progress: { phase: 'walking' } })
    expect(view.container.textContent).toContain('Walking files')

    view.rerender({ phase: 'classifying' })

    const text = view.container.textContent ?? ''
    expect(text).toContain('Finishing scan…')
    expect(text).not.toContain('Walking files')
  })

  it('keeps the pending cancellation and error visible', () => {
    const view = renderScreen({
      progress: { phase: 'walking' },
      cancelRequested: true,
      error: 'The desktop shell stopped responding.',
    })

    const button = view.container.querySelector('button')
    expect(button?.textContent).toBe('Stopping…')
    expect(button?.disabled).toBe(true)
    const statuses = [...view.container.querySelectorAll('[role="status"]')]
    expect(
      statuses.some(
        (status) =>
          status.textContent === 'The desktop shell stopped responding.',
      ),
    ).toBe(true)
  })

  it('advances the elapsed timer and clears it on unmount', () => {
    vi.useFakeTimers()
    vi.setSystemTime(new Date('2026-01-01T00:00:00Z'))
    const view = renderScreen({})

    expect(view.container.textContent).toContain('0:00')
    act(() => {
      vi.advanceTimersByTime(65_000)
    })
    expect(view.container.textContent).toContain('1:05')

    act(() => root?.unmount())
    root = null
    expect(vi.getTimerCount()).toBe(0)
  })
})
