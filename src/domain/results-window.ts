/**
 * Shared result-window limits and generic bounded-list helpers.
 * The worker-owned result model applies the page size before data crosses into
 * React. The generic helpers remain useful for isolated windowing tests.
 */

export const RESULTS_PAGE_SIZE = 100
export const TREEMAP_ITEM_LIMIT = 60

export interface ResultPage<T> {
  items: T[]
  pageIndex: number
  pageCount: number
  from: number
  to: number
  total: number
}

export function paginateResults<T>(
  items: ReadonlyArray<T>,
  requestedPage: number,
  pageSize = RESULTS_PAGE_SIZE,
): ResultPage<T> {
  if (!Number.isSafeInteger(requestedPage)) {
    throw new Error('Result page index must be an integer.')
  }
  if (!Number.isSafeInteger(pageSize) || pageSize <= 0) {
    throw new Error('Result page size must be a positive integer.')
  }
  const total = items.length
  const pageCount = Math.max(1, Math.ceil(total / pageSize))
  const pageIndex = Math.min(Math.max(0, requestedPage), pageCount - 1)
  const start = pageIndex * pageSize
  const pageItems = items.slice(start, start + pageSize)

  return {
    items: pageItems,
    pageIndex,
    pageCount,
    from: total === 0 ? 0 : start + 1,
    to: start + pageItems.length,
    total,
  }
}

export function limitTreemapItems<T>(items: ReadonlyArray<T>): T[] {
  return items.slice(0, TREEMAP_ITEM_LIMIT)
}
