import { act } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, describe, expect, it, vi } from 'vitest'
import type { CleanupReceipt } from './cleanup-receipt'
import { ReportScreen } from './report-screen'
import type { RefreshMode, RefreshState } from './scanner-shared'

let root: Root | null = null
let container: HTMLDivElement | null = null

afterEach(() => {
  if (root !== null) act(() => root?.unmount())
  root = null
  container?.remove()
  container = null
})

function baseReceipt(overrides: Partial<CleanupReceipt> = {}): CleanupReceipt {
  return {
    moved: 2,
    bytes: 2048,
    failures: [],
    failureCount: 0,
    retryableFailures: 0,
    skipped: [],
    skippedCount: 0,
    mode: 'trash',
    attempted: 2,
    processed: 2,
    groupId: 'group-1',
    outcome: 'confirmed',
    incomplete: false,
    incompleteReason: null,
    warning: null,
    retryUnavailableReason: null,
    restoreState: 'idle',
    restoreCount: null,
    restoreError: null,
    ...overrides,
  }
}

function renderReport(props: {
  report?: Partial<CleanupReceipt>
  pending?: boolean
  refreshState: RefreshState
  refreshMode?: RefreshMode
  refreshError?: string | null
  onRestore?: () => void
  onRetryFailed?: () => void
  onRetryRefresh?: () => void
  onViewResults?: () => void
  onScanAgain?: () => void
  onBackToStart?: () => void
}): HTMLDivElement {
  const host = document.createElement('div')
  document.body.append(host)
  container = host
  root = createRoot(host)
  act(() => {
    root?.render(
      <ReportScreen
        report={baseReceipt(props.report)}
        pending={props.pending ?? false}
        onRestore={props.onRestore ?? (() => undefined)}
        onRetryFailed={props.onRetryFailed ?? (() => undefined)}
        refreshState={props.refreshState}
        refreshMode={props.refreshMode}
        refreshError={props.refreshError ?? null}
        onRetryRefresh={props.onRetryRefresh ?? (() => undefined)}
        onViewResults={props.onViewResults ?? (() => undefined)}
        onScanAgain={props.onScanAgain ?? (() => undefined)}
        onBackToStart={props.onBackToStart ?? (() => undefined)}
      />,
    )
  })
  return host
}

function buttonByText(
  host: HTMLElement,
  label: string,
): HTMLButtonElement | undefined {
  return [...host.querySelectorAll('button')].find(
    (button) => button.textContent?.trim() === label,
  )
}

describe('ReportScreen', () => {
  it('shows honest incremental status copy and keeps Restore disabled while refresh is pending', () => {
    const view = renderReport({
      refreshState: 'pending',
      refreshMode: 'incremental',
    })

    expect(view.textContent).toContain(
      'Updating changed folders in the background…',
    )
    expect(view.textContent).not.toContain('Refreshing the full scan target')
    const restore = buttonByText(view, 'Restore last cleanup')
    expect(restore?.disabled).toBe(true)
    expect(buttonByText(view, 'View refreshed results')).toBeUndefined()
  })

  it('enables View refreshed results and Restore once incremental refresh completes', () => {
    const onRestore = vi.fn()
    const onViewResults = vi.fn()
    const view = renderReport({
      refreshState: 'ready',
      refreshMode: 'incremental',
      onRestore,
      onViewResults,
    })

    expect(view.textContent).toContain('Refreshed results are ready.')
    const restore = buttonByText(view, 'Restore last cleanup')
    const viewResults = buttonByText(view, 'View refreshed results')
    expect(restore?.disabled).toBe(false)
    expect(viewResults?.disabled).toBe(false)

    act(() => restore?.click())
    act(() => viewResults?.click())
    expect(onRestore).toHaveBeenCalledTimes(1)
    expect(onViewResults).toHaveBeenCalledTimes(1)
  })

  it('shows full-target status copy and enables Retry rescan on refresh error', () => {
    const onRetryRefresh = vi.fn()
    const view = renderReport({
      refreshState: 'error',
      refreshMode: 'full',
      refreshError: 'The automatic rescan failed: disk disconnected.',
      onRetryRefresh,
    })

    expect(view.textContent).toContain(
      'The automatic rescan failed: disk disconnected.',
    )
    const retry = buttonByText(view, 'Retry rescan')
    expect(retry?.disabled).toBe(false)
    act(() => retry?.click())
    expect(onRetryRefresh).toHaveBeenCalledTimes(1)
  })

  it('gates Retry failed until refresh completes cleanly', () => {
    const onRetryFailed = vi.fn()
    const pendingView = renderReport({
      report: {
        moved: 1,
        failureCount: 1,
        retryableFailures: 1,
        failures: [{ path: '/Users/demo/busy.bin', reason: 'File is busy' }],
      },
      refreshState: 'pending',
      refreshMode: 'full',
      onRetryFailed,
    })
    expect(buttonByText(pendingView, 'Retry failed')?.disabled).toBe(true)

    act(() => root?.unmount())
    root = null
    container?.remove()
    container = null

    const readyView = renderReport({
      report: {
        moved: 1,
        failureCount: 1,
        retryableFailures: 1,
        failures: [{ path: '/Users/demo/busy.bin', reason: 'File is busy' }],
      },
      refreshState: 'ready',
      refreshMode: 'full',
      onRetryFailed,
    })
    const retry = buttonByText(readyView, 'Retry failed')
    expect(retry?.disabled).toBe(false)
    act(() => retry?.click())
    expect(onRetryFailed).toHaveBeenCalledTimes(1)
  })

  it('reports zero permanent deletions honestly instead of claiming items were erased', () => {
    const view = renderReport({
      report: {
        mode: 'permanent',
        moved: 0,
        bytes: 0,
        attempted: 9,
        processed: 9,
        skippedCount: 9,
        skipped: [
          {
            path: '/Users/demo/Library/Caches/Google/Chrome',
            reason: 'owning application is running: Google Chrome',
          },
        ],
      },
      refreshState: 'ready',
      refreshMode: 'incremental',
    })

    expect(view.textContent).toContain('0 of 9 items permanently deleted')
    expect(view.textContent).toContain('No items were permanently deleted.')
    expect(view.textContent).not.toContain(
      'Items were permanently deleted. This cannot be undone.',
    )
    expect(view.textContent).toContain('9 items skipped.')
    expect(view.querySelector('.pb-report-icon--warning')).not.toBeNull()
  })

  it('shows the permanent-deletion warning when at least one item was permanently deleted', () => {
    const view = renderReport({
      report: {
        mode: 'permanent',
        moved: 5,
        bytes: 5_000,
        attempted: 9,
        processed: 9,
        skippedCount: 4,
      },
      refreshState: 'ready',
      refreshMode: 'incremental',
    })

    expect(view.textContent).toContain('5 of 9 items permanently deleted')
    expect(view.textContent).toContain(
      'Items were permanently deleted. This cannot be undone.',
    )
    expect(view.querySelector('.pb-report-icon--warning')).not.toBeNull()
  })
})
