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
})
