import { act } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, describe, expect, it } from 'vitest'
import type { CleanupReviewItem } from '../domain/result-model'
import { ReviewScreen } from './review-screen'

let root: Root | null = null
let container: HTMLDivElement | null = null

afterEach(() => {
  if (root !== null) act(() => root?.unmount())
  root = null
  container?.remove()
  container = null
})

function reviewItem(
  overrides: Partial<CleanupReviewItem> = {},
): CleanupReviewItem {
  return {
    path: '/Users/demo/.npm/_cacache',
    name: '_cacache',
    kind: 'dir',
    logicalBytes: 4096,
    estimatedCleanupBytes: 4096,
    modifiedTime: 1_700_000_000,
    deletionAuthorized: true,
    categoryLabel: 'npm cache',
    costLine: 'npm re-downloads packages on demand.',
    vetoes: [],
    ownerProcessNames: [],
    receipt: {
      verdict: 'safe',
      score: 75,
      flags: { large: false, stale: true },
      category: { id: 'npm-cache', label: 'npm cache', rating: 'safe' },
      signals: [],
      vetoes: [],
      ownerProcessNames: [],
    },
    ...overrides,
  }
}

describe('ReviewScreen recommendation disclaimers', () => {
  it('shows the rule-based disclaimer and distinguishes categorized caches from uncategorized temp/cache heuristics', () => {
    const items: CleanupReviewItem[] = [
      reviewItem(),
      reviewItem({
        path: '/Users/demo/.cache/custom-app/old.log',
        name: 'old.log',
        kind: 'file',
        categoryLabel: null,
        costLine: null,
        receipt: {
          verdict: 'safe',
          score: 75,
          flags: { large: true, stale: true },
          signals: [],
          vetoes: [],
          ownerProcessNames: [],
        },
      }),
    ]

    container = document.createElement('div')
    document.body.append(container)
    root = createRoot(container)

    act(() =>
      root?.render(
        <ReviewScreen
          items={items}
          reviewCache={
            new Map([
              [
                '0',
                {
                  offset: 0,
                  nextOffset: null,
                  total: 2,
                  requestedPaths: 2,
                  estimatedBytes: 8192,
                  hasReviewItems: false,
                  permanentAllowed: false,
                  categories: [
                    {
                      label: 'npm cache',
                      isCategorized: true,
                      verdict: 'safe',
                      count: 1,
                      estimatedBytes: 4096,
                    },
                    {
                      label: 'Uncategorized',
                      isCategorized: false,
                      verdict: 'safe',
                      count: 1,
                      estimatedBytes: 4096,
                    },
                  ],
                  items,
                },
              ],
            ])
          }
          summary={{
            total: 2,
            included: 2,
            estimatedBytes: 8192,
            hasReviewItems: false,
            permanentAllowed: false,
            categories: [
              {
                label: 'npm cache',
                isCategorized: true,
                verdict: 'safe',
                count: 1,
                estimatedBytes: 4096,
              },
              {
                label: 'Uncategorized',
                isCategorized: false,
                verdict: 'safe',
                count: 1,
                estimatedBytes: 4096,
              },
            ],
          }}
          offset={0}
          isDesktop={true}
          permanentConfirmed={false}
          pending={false}
          error={null}
          reviewError={null}
          reviewPending={false}
          onPermanentToggle={() => undefined}
          onConfirm={() => undefined}
          onLoadOffset={() => Promise.resolve(null)}
          onRetryReview={() => undefined}
          onBack={() => undefined}
        />,
      ),
    )

    expect(
      container.querySelector('[data-testid="review-disclaimer"]')?.textContent,
    ).toContain('Recommendations are rule-based, not guarantees.')
    expect(container.querySelector('.pb-permanent-row')).toBeNull()
    expect(
      container.querySelector('[data-testid="permanent-disabled-notice"]')
        ?.textContent,
    ).toContain('Heuristic matches move to Trash only.')

    const groupRows = [...container.querySelectorAll('.pb-review-group-row')]
    expect(groupRows).toHaveLength(2)

    const npmGroup = groupRows.find((row) =>
      row.textContent?.includes('npm cache'),
    )
    const uncategorizedGroup = groupRows.find((row) =>
      row.textContent?.includes('Uncategorized'),
    )

    expect(npmGroup?.textContent).toContain(
      'Typically rebuilds when needed; verify paths before cleaning',
    )
    expect(uncategorizedGroup?.textContent).toContain(
      'Matched temp or cache heuristics; verify paths before cleaning',
    )
    expect(uncategorizedGroup?.textContent).not.toContain('rebuilds')
  })

  it('offers permanent deletion on desktop only when every selected item is catalog-safe', () => {
    const items: CleanupReviewItem[] = [reviewItem()]
    container = document.createElement('div')
    document.body.append(container)
    root = createRoot(container)

    act(() =>
      root?.render(
        <ReviewScreen
          items={items}
          reviewCache={
            new Map([
              [
                '0',
                {
                  offset: 0,
                  nextOffset: null,
                  total: 1,
                  requestedPaths: 1,
                  estimatedBytes: 4096,
                  hasReviewItems: false,
                  permanentAllowed: true,
                  categories: [
                    {
                      label: 'npm cache',
                      isCategorized: true,
                      verdict: 'safe',
                      count: 1,
                      estimatedBytes: 4096,
                    },
                  ],
                  items,
                },
              ],
            ])
          }
          summary={{
            total: 1,
            included: 1,
            estimatedBytes: 4096,
            hasReviewItems: false,
            permanentAllowed: true,
            categories: [
              {
                label: 'npm cache',
                isCategorized: true,
                verdict: 'safe',
                count: 1,
                estimatedBytes: 4096,
              },
            ],
          }}
          offset={0}
          isDesktop={true}
          permanentConfirmed={false}
          pending={false}
          error={null}
          reviewError={null}
          reviewPending={false}
          onPermanentToggle={() => undefined}
          onConfirm={() => undefined}
          onLoadOffset={() => Promise.resolve(null)}
          onRetryReview={() => undefined}
          onBack={() => undefined}
        />,
      ),
    )

    expect(container.querySelector('.pb-permanent-row')).not.toBeNull()
    expect(
      container.querySelector('[data-testid="permanent-disabled-notice"]'),
    ).toBeNull()
  })

  it('displays full-selection category totals even for categories beyond the active chunk', () => {
    const items: CleanupReviewItem[] = [reviewItem()]
    container = document.createElement('div')
    document.body.append(container)
    root = createRoot(container)

    act(() =>
      root?.render(
        <ReviewScreen
          items={items}
          reviewCache={
            new Map([
              [
                '0',
                {
                  offset: 0,
                  nextOffset: 100,
                  total: 105,
                  requestedPaths: 105,
                  estimatedBytes: 500_000,
                  hasReviewItems: true,
                  permanentAllowed: false,
                  categories: [
                    {
                      label: 'npm cache',
                      isCategorized: true,
                      verdict: 'safe',
                      count: 100,
                      estimatedBytes: 400_000,
                    },
                    {
                      label: 'pip cache',
                      isCategorized: true,
                      verdict: 'review',
                      count: 5,
                      estimatedBytes: 100_000,
                    },
                  ],
                  items,
                },
              ],
            ])
          }
          summary={{
            total: 105,
            included: 1,
            estimatedBytes: 500_000,
            hasReviewItems: true,
            permanentAllowed: false,
            categories: [
              {
                label: 'npm cache',
                isCategorized: true,
                verdict: 'safe',
                count: 100,
                estimatedBytes: 400_000,
              },
              {
                label: 'pip cache',
                isCategorized: true,
                verdict: 'review',
                count: 5,
                estimatedBytes: 100_000,
              },
            ],
          }}
          offset={0}
          isDesktop={true}
          permanentConfirmed={false}
          pending={false}
          error={null}
          reviewError={null}
          reviewPending={false}
          onPermanentToggle={() => undefined}
          onConfirm={() => undefined}
          onLoadOffset={() => Promise.resolve(null)}
          onRetryReview={() => undefined}
          onBack={() => undefined}
        />,
      ),
    )

    const groupRows = [...container.querySelectorAll('.pb-review-group-row')]
    expect(groupRows).toHaveLength(2)
    expect(groupRows[0]?.textContent).toContain('npm cache')
    expect(groupRows[0]?.textContent).toContain('100 items')
    expect(groupRows[1]?.textContent).toContain('pip cache')
    expect(groupRows[1]?.textContent).toContain('5 items')
  })
})
