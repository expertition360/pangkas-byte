import { act } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, describe, expect, it, vi } from 'vitest'
import type { TriageItem } from '../domain/gateway'
import { ReceiptDrawer } from './receipt-dialog'

let root: Root | null = null
let container: HTMLDivElement | null = null

afterEach(() => {
  if (root !== null) act(() => root?.unmount())
  root = null
  container?.remove()
  container = null
})

function sampleItem(overrides: Partial<TriageItem> = {}): TriageItem {
  return {
    path: '/Users/demo/.npm/_cacache',
    name: '_cacache',
    kind: 'dir',
    logicalBytes: 4096,
    modifiedTime: 1_700_000_000,
    deletionAuthorized: true,
    receipt: {
      verdict: 'safe',
      score: 10,
      flags: { large: false, stale: true },
      category: { id: 'npm-cache', label: 'npm cache', rating: 'safe' },
      signals: [
        {
          id: 'category',
          label: 'Category',
          points: 10,
          detail: 'npm cache',
        },
      ],
      vetoes: [],
      ownerProcessNames: [],
    },
    categoryLabel: 'npm cache',
    costLine: 'Packages will re-download on next install.',
    vetoes: [],
    ownerProcessNames: [],
    ...overrides,
  }
}

describe('ReceiptDrawer native dialog', () => {
  it('renders a native <dialog> without redundant ARIA modal roles and invokes onClose once when closed', () => {
    const onClose = vi.fn()
    container = document.createElement('div')
    document.body.append(container)
    root = createRoot(container)

    act(() =>
      root?.render(
        <ReceiptDrawer
          item={sampleItem()}
          onClose={onClose}
          onCleanReviewItem={() => undefined}
          cleanupPending={false}
          cleanupAuthorized={true}
        />,
      ),
    )

    const dialog = container.querySelector<HTMLDialogElement>(
      'dialog[data-testid="receipt-drawer"]',
    )
    expect(dialog).not.toBeNull()
    expect(dialog?.getAttribute('role')).toBeNull()
    expect(dialog?.getAttribute('aria-modal')).toBeNull()
    expect(dialog?.getAttribute('closedby')).toBe('any')
    expect(dialog?.getAttribute('aria-labelledby')).toBe('receipt-title')
    expect(dialog?.querySelector('h1#receipt-title')?.textContent).toBe(
      'Item receipt',
    )

    const closeButton = dialog?.querySelector<HTMLButtonElement>(
      'button[aria-label="Close receipt"]',
    )
    expect(closeButton).not.toBeNull()

    act(() => closeButton?.click())
    expect(onClose).toHaveBeenCalledTimes(1)
  })

  it('distinguishes categorized caches from uncategorized temp/cache heuristics and displays a disclaimer', () => {
    container = document.createElement('div')
    document.body.append(container)
    root = createRoot(container)

    act(() =>
      root?.render(
        <ReceiptDrawer
          item={sampleItem()}
          onClose={() => undefined}
          onCleanReviewItem={() => undefined}
          cleanupPending={false}
          cleanupAuthorized={true}
        />,
      ),
    )

    expect(container.querySelector('#receipt-summary')?.textContent).toContain(
      'npm cache typically rebuilds automatically when needed',
    )
    expect(
      container.querySelector('[data-testid="receipt-disclaimer"]')
        ?.textContent,
    ).toContain('rule-based recommendation, not a guarantee')

    const uncategorizedSafe = sampleItem({
      path: '/Users/demo/.cache/custom-app/old.log',
      name: 'old.log',
      kind: 'file',
      categoryLabel: null,
      costLine: null,
      receipt: {
        verdict: 'safe',
        score: 75,
        flags: { large: true, stale: true },
        signals: [
          {
            id: 'location',
            label: 'Inside a temp/cache location',
            points: 25,
            detail: 'cache-temp',
          },
        ],
        vetoes: [],
        ownerProcessNames: [],
      },
    })

    act(() =>
      root?.render(
        <ReceiptDrawer
          item={uncategorizedSafe}
          onClose={() => undefined}
          onCleanReviewItem={() => undefined}
          cleanupPending={false}
          cleanupAuthorized={true}
        />,
      ),
    )

    const summary = container.querySelector('#receipt-summary')?.textContent
    expect(summary).toContain('Matched temp or cache heuristics')
    expect(summary).not.toContain('rebuilds automatically')
  })
})
