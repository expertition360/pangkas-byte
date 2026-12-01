import { describe, expect, it } from 'vitest'
import {
  RESULTS_PAGE_SIZE,
  TREEMAP_ITEM_LIMIT,
  limitTreemapItems,
  paginateResults,
} from './results-window'

describe('large result presentation window', () => {
  const results = Array.from({ length: 107_860 }, (_, index) => index)

  it('mounts one bounded page while preserving the full result count', () => {
    const page = paginateResults(results, 0)

    expect(page.items).toHaveLength(RESULTS_PAGE_SIZE)
    expect(page.from).toBe(1)
    expect(page.to).toBe(100)
    expect(page.total).toBe(107_860)
    expect(page.pageCount).toBe(1_079)
  })

  it('clamps out-of-range pages and keeps the final remainder', () => {
    const page = paginateResults(results, 9_999)

    expect(page.pageIndex).toBe(1_078)
    expect(page.items).toHaveLength(60)
    expect(page.from).toBe(107_801)
    expect(page.to).toBe(107_860)
  })

  it('bounds treemap work independently from the table page', () => {
    expect(limitTreemapItems(results)).toHaveLength(TREEMAP_ITEM_LIMIT)
  })

  it('rejects invalid page numbers and sizes', () => {
    expect(() => paginateResults(results, Number.NaN)).toThrow(/integer/)
    expect(() => paginateResults(results, 1.5)).toThrow(/integer/)
    expect(() => paginateResults(results, 0, 0)).toThrow(/positive integer/)
  })
})
