import { act } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, describe, expect, it, vi } from 'vitest'
import type { ResultTreeRow } from '../domain/result-model'
import { ExplorerItemDetails } from './explorer-details'

const scanRootPath = '/Users/demo'

function resultRow(overrides: Partial<ResultTreeRow> = {}): ResultTreeRow {
  return {
    path: '/Users/demo/.npm/_cacache',
    parentPath: '/Users/demo/.npm',
    name: '_cacache',
    kind: 'dir',
    depth: 2,
    logicalBytes: 1024,
    allocatedBytes: 1024,
    allocatedKnown: true,
    modifiedTime: null,
    visible: true,
    deletionAuthorized: true,
    selectable: true,
    contextOnly: false,
    selectionState: 'unselected',
    includedByPath: null,
    includedByName: null,
    estimatedCleanupBytes: 512,
    verdict: 'safe',
    large: false,
    stale: false,
    reason: 'Cache data can be rebuilt.',
    hasChildren: false,
    childrenComplete: true,
    omittedChildrenCount: null,
    omittedChildrenBytes: null,
    omissionReason: null,
    directoryComplete: true,
    estimated: false,
    unknownGaps: 0,
    notableFiles: 3,
    directories: 0,
    foldedFiles: 0,
    foldedBytes: 0,
    percentOfParent: null,
    isSymlink: false,
    duplicateLink: false,
    countsTowardUnique: true,
    ...overrides,
  }
}

let root: Root | null = null
let container: HTMLDivElement | null = null

afterEach(() => {
  if (root !== null) act(() => root?.unmount())
  root = null
  container?.remove()
  container = null
})

function renderDetails(
  row: ResultTreeRow | null,
  handlers: {
    onDeselectParent?: (path: string) => void
    onOpenReceipt?: (path: string) => void
    onShowInTree?: (path: string) => void
    onEscape?: () => void
  } = {},
): HTMLDivElement {
  container = document.createElement('div')
  document.body.append(container)
  root = createRoot(container)
  act(() =>
    root?.render(
      <ExplorerItemDetails
        row={row}
        scanRootPath={scanRootPath}
        selectionBusy={false}
        onDeselectParent={handlers.onDeselectParent ?? (() => undefined)}
        onOpenReceipt={handlers.onOpenReceipt ?? (() => undefined)}
        onShowInTree={handlers.onShowInTree}
        onEscape={handlers.onEscape ?? (() => undefined)}
      />,
    ),
  )
  return container
}

describe('focused Explorer item details', () => {
  it('shows the full path, reason, and receipt action for a candidate', () => {
    const onOpenReceipt = vi.fn()
    const view = renderDetails(resultRow(), { onOpenReceipt })

    expect(
      view.querySelector('[data-testid="explorer-details-path"]')?.textContent,
    ).toBe('/Users/demo/.npm/_cacache')
    expect(
      view.querySelector('[data-testid="explorer-details-reason"]')
        ?.textContent,
    ).toContain('Cache data can be rebuilt.')
    expect(view.textContent).toContain('Safe to clean')

    const receipt = view.querySelector<HTMLButtonElement>(
      'button[aria-label="View receipt for /Users/demo/.npm/_cacache"]',
    )
    expect(receipt?.textContent).toBe('View receipt')
    act(() => receipt?.click())
    expect(onOpenReceipt).toHaveBeenCalledWith('/Users/demo/.npm/_cacache')
  })

  it('names the including parent and offers Deselect parent for inherited rows', () => {
    const onDeselectParent = vi.fn()
    const view = renderDetails(
      resultRow({
        selectionState: 'included',
        includedByPath: '/Users/demo/Library/Developer/Xcode/DerivedData',
        includedByName: 'DerivedData',
        deletionAuthorized: true,
      }),
      { onDeselectParent },
    )

    expect(
      view.querySelector('[data-testid="explorer-details-inherited"]')
        ?.textContent,
    ).toContain('Included via DerivedData')
    const deselect = [
      ...view.querySelectorAll<HTMLButtonElement>('button'),
    ].find((button) => button.textContent === 'Deselect parent')
    expect(deselect).toBeDefined()
    act(() => deselect?.click())
    expect(onDeselectParent).toHaveBeenCalledWith(
      '/Users/demo/Library/Developer/Xcode/DerivedData',
    )
  })

  it('explains root, context, and view-only rows without offering a receipt', () => {
    const rootView = renderDetails(
      resultRow({ path: scanRootPath, name: 'demo' }),
    )
    expect(rootView.querySelector('button')).toBeNull()
    expect(rootView.textContent).toContain('Scan root.')

    const contextView = renderDetails(
      resultRow({
        path: '/Users/demo/.npm/explorer-context',
        name: 'explorer-context',
        visible: false,
        selectable: false,
        contextOnly: true,
        deletionAuthorized: false,
      }),
    )
    expect(contextView.querySelector('button')).toBeNull()
    expect(contextView.textContent).toContain('Context ancestor.')

    const viewOnly = renderDetails(
      resultRow({
        path: '/Users/demo/.npm/explorer-boundary/item-319',
        name: 'item-319',
        visible: false,
        selectable: false,
        deletionAuthorized: false,
      }),
    )
    expect(viewOnly.querySelector('button')).toBeNull()
    expect(viewOnly.textContent).toContain(
      'View only: not a cleanup candidate.',
    )
  })

  it('reports omitted contents with bytes and returns focus on Escape', () => {
    const onEscape = vi.fn()
    const view = renderDetails(
      resultRow({
        childrenComplete: false,
        omittedChildrenCount: 12,
        omittedChildrenBytes: 2 * 1024 * 1024,
      }),
      { onEscape },
    )

    expect(
      view.querySelector('[data-testid="explorer-details-omission"]')
        ?.textContent,
    ).toContain('12 items omitted from this result. 2 MB omitted.')

    const section = view.querySelector<HTMLElement>(
      '[data-testid="explorer-details"]',
    )
    act(() =>
      section?.dispatchEvent(
        new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }),
      ),
    )
    expect(onEscape).toHaveBeenCalledTimes(1)
  })

  it('offers Show in tree for non-root items when provided', () => {
    const onShowInTree = vi.fn()
    const view = renderDetails(resultRow(), { onShowInTree })
    const showInTree = view.querySelector<HTMLButtonElement>(
      'button[aria-label="Show /Users/demo/.npm/_cacache in tree"]',
    )
    expect(showInTree?.textContent).toBe('Show in tree')
    act(() => showInTree?.click())
    expect(onShowInTree).toHaveBeenCalledWith('/Users/demo/.npm/_cacache')

    const rootView = renderDetails(
      resultRow({ path: scanRootPath, name: 'demo' }),
      { onShowInTree },
    )
    expect(rootView.querySelector('button')).toBeNull()
  })
})
