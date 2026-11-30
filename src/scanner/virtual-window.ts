/**
 * Explorer rows are single-line at desktop pointer precision. CSS owns the
 * rendered height through EXPLORER_ROW_HEIGHT_VARIABLE so virtual offsets and
 * painted rows stay in agreement; these constants are the fallback and the
 * coarse-pointer default defined by the same stylesheet.
 */
export const EXPLORER_ROW_HEIGHT = 28
export const EXPLORER_ROW_HEIGHT_COARSE = 44
export const EXPLORER_ROW_HEIGHT_VARIABLE = '--pb-explorer-row-height'
export const RESULT_TABLE_HEADER_HEIGHT = 32
export const REVIEW_ROW_HEIGHT = 72
export const VIRTUAL_OVERSCAN = 8
export const RESULT_PAGE_CACHE_LIMIT = 3
export const REVIEW_CHUNK_CACHE_LIMIT = 3
export const PHYSICAL_SCROLL_WINDOW_ROWS = 2_048
export const PHYSICAL_SCROLL_REBASE_ROWS = 1_024
export const PHYSICAL_SCROLL_EDGE_BUFFER_ROWS = 256

export interface VirtualRange {
  start: number
  end: number
  offsetTop: number
  offsetBottom: number
}

export interface BoundedScrollWindow {
  logicalStart: number
  logicalEnd: number
  physicalRows: number
  physicalHeight: number
}

export interface BoundedScrollPosition {
  logicalStart: number
  scrollTop: number
}

export type BoundedScrollEdge = 'start' | 'end'

function validateItemGeometry(
  totalItems: number,
  itemHeight: number,
  windowRows: number,
): void {
  if (!Number.isSafeInteger(totalItems) || totalItems < 0) {
    throw new Error('Bounded item count must be a non-negative integer.')
  }
  if (!Number.isFinite(itemHeight) || itemHeight <= 0) {
    throw new Error('Bounded item height must be a positive number.')
  }
  if (!Number.isSafeInteger(windowRows) || windowRows <= 0) {
    throw new Error('Bounded window rows must be a positive integer.')
  }
}

function clamp(value: number, minimum: number, maximum: number): number {
  return Math.min(maximum, Math.max(minimum, value))
}

/** Parse a positive pixel length such as "28px". */
export function parseCssPixelValue(
  value: string | null | undefined,
): number | null {
  if (value === null || value === undefined) return null
  const match = /^\s*(-?\d+(?:\.\d+)?)px\s*$/.exec(value)
  if (match === null || match[1] === undefined) return null
  const parsed = Number.parseFloat(match[1])
  if (!Number.isFinite(parsed) || parsed <= 0) return null
  return parsed
}

/**
 * Resolve the Explorer row height from the stylesheet value the table renders
 * with. A missing or malformed value falls back to the coarse or desktop
 * default so virtualization never divides by zero.
 */
export function resolveExplorerRowHeight(
  computedValue: string | null | undefined,
  coarsePointer: boolean,
): number {
  return (
    parseCssPixelValue(computedValue) ??
    (coarsePointer ? EXPLORER_ROW_HEIGHT_COARSE : EXPLORER_ROW_HEIGHT)
  )
}

export function getBoundedScrollWindow(
  totalItems: number,
  itemHeight: number,
  windowRows = PHYSICAL_SCROLL_WINDOW_ROWS,
): BoundedScrollWindow {
  validateItemGeometry(totalItems, itemHeight, windowRows)
  const physicalRows = Math.min(totalItems, windowRows)
  return {
    logicalStart: 0,
    logicalEnd: physicalRows,
    physicalRows,
    physicalHeight: physicalRows * itemHeight,
  }
}

/**
 * Keep the physical scrollbar small while preserving the logical row under it.
 * The caller applies the returned scrollTop to the same element after moving
 * the logical window start.
 */
export function rebaseBoundedScrollPosition(
  totalItems: number,
  itemHeight: number,
  logicalStart: number,
  scrollTop: number,
  viewportHeight: number,
  windowRows = PHYSICAL_SCROLL_WINDOW_ROWS,
): BoundedScrollPosition {
  validateItemGeometry(totalItems, itemHeight, windowRows)
  if (!Number.isSafeInteger(logicalStart) || logicalStart < 0) {
    throw new Error('Bounded logical start must be a non-negative integer.')
  }
  if (!Number.isFinite(scrollTop) || scrollTop < 0) {
    throw new Error('Bounded scroll position must be a non-negative number.')
  }
  if (!Number.isFinite(viewportHeight) || viewportHeight < 0) {
    throw new Error('Bounded viewport height must be a non-negative number.')
  }

  const window = getBoundedScrollWindow(totalItems, itemHeight, windowRows)
  const maxLogicalStart = Math.max(0, totalItems - window.physicalRows)
  const nextStart = clamp(logicalStart, 0, maxLogicalStart)
  const maxScrollTop = Math.max(0, window.physicalHeight - viewportHeight)
  const nextScrollTop = clamp(scrollTop, 0, maxScrollTop)
  if (totalItems <= window.physicalRows) {
    return { logicalStart: nextStart, scrollTop: nextScrollTop }
  }

  const maxSafeBuffer = Math.floor(maxScrollTop / 4)
  if (maxSafeBuffer <= 0) {
    return { logicalStart: nextStart, scrollTop: nextScrollTop }
  }
  const edgeBuffer = Math.min(
    Math.min(PHYSICAL_SCROLL_EDGE_BUFFER_ROWS, window.physicalRows / 4) *
      itemHeight,
    maxSafeBuffer,
  )
  const maxSafeRebaseRows = Math.max(
    1,
    Math.floor((maxScrollTop - edgeBuffer * 2) / itemHeight),
  )
  const rebaseRows = Math.min(
    PHYSICAL_SCROLL_REBASE_ROWS,
    Math.max(1, Math.floor(window.physicalRows / 2)),
    maxSafeRebaseRows,
  )
  if (nextScrollTop <= edgeBuffer && nextStart > 0) {
    const shift = Math.min(rebaseRows, nextStart)
    return {
      logicalStart: nextStart - shift,
      scrollTop: Math.min(maxScrollTop, nextScrollTop + shift * itemHeight),
    }
  }
  if (
    nextScrollTop >= maxScrollTop - edgeBuffer &&
    nextStart < maxLogicalStart
  ) {
    const shift = Math.min(rebaseRows, maxLogicalStart - nextStart)
    return {
      logicalStart: nextStart + shift,
      scrollTop: Math.max(0, nextScrollTop - shift * itemHeight),
    }
  }
  return { logicalStart: nextStart, scrollTop: nextScrollTop }
}

export function getBoundedScrollEdgePosition(
  totalItems: number,
  itemHeight: number,
  viewportHeight: number,
  edge: BoundedScrollEdge,
  windowRows = PHYSICAL_SCROLL_WINDOW_ROWS,
): BoundedScrollPosition {
  if (edge !== 'start' && edge !== 'end') {
    throw new Error('Bounded scroll edge must be start or end.')
  }
  if (!Number.isFinite(viewportHeight) || viewportHeight < 0) {
    throw new Error('Bounded viewport height must be a non-negative number.')
  }
  const window = getBoundedScrollWindow(totalItems, itemHeight, windowRows)
  return {
    logicalStart:
      edge === 'end' ? Math.max(0, totalItems - window.physicalRows) : 0,
    scrollTop:
      edge === 'end' ? Math.max(0, window.physicalHeight - viewportHeight) : 0,
  }
}

export function getVirtualRange(
  totalItems: number,
  scrollTop: number,
  viewportHeight: number,
  itemHeight: number,
  overscan = VIRTUAL_OVERSCAN,
): VirtualRange {
  if (!Number.isSafeInteger(totalItems) || totalItems < 0) {
    throw new Error('Virtual item count must be a non-negative integer.')
  }
  if (!Number.isFinite(scrollTop) || scrollTop < 0) {
    throw new Error('Virtual scroll position must be a non-negative number.')
  }
  if (!Number.isFinite(viewportHeight) || viewportHeight < 0) {
    throw new Error('Virtual viewport height must be a non-negative number.')
  }
  if (!Number.isFinite(itemHeight) || itemHeight <= 0) {
    throw new Error('Virtual item height must be a positive number.')
  }
  if (!Number.isSafeInteger(overscan) || overscan < 0) {
    throw new Error('Virtual overscan must be a non-negative integer.')
  }

  const firstVisible = Math.min(totalItems, Math.floor(scrollTop / itemHeight))
  const lastVisible = Math.min(
    totalItems,
    Math.ceil((scrollTop + viewportHeight) / itemHeight),
  )
  const start = Math.max(0, firstVisible - overscan)
  const end = Math.min(totalItems, lastVisible + overscan)
  return {
    start,
    end: Math.max(start, end),
    offsetTop: start * itemHeight,
    offsetBottom: Math.max(0, (totalItems - Math.max(start, end)) * itemHeight),
  }
}

export function pageIndexForRow(rowIndex: number, pageSize: number): number {
  if (!Number.isSafeInteger(rowIndex) || rowIndex < 0) {
    throw new Error('Virtual row index must be a non-negative integer.')
  }
  if (!Number.isSafeInteger(pageSize) || pageSize <= 0) {
    throw new Error('Virtual page size must be a positive integer.')
  }
  return Math.floor(rowIndex / pageSize)
}

export function setBoundedWindowValue<T>(
  current: ReadonlyMap<string, T>,
  key: string,
  value: T,
  limit: number,
): Map<string, T> {
  if (!Number.isSafeInteger(limit) || limit <= 0) {
    throw new Error('Bounded window limit must be a positive integer.')
  }
  const next = new Map(current)
  next.delete(key)
  next.set(key, value)
  while (next.size > limit) {
    const oldest = next.keys().next().value
    if (oldest === undefined) break
    next.delete(oldest)
  }
  return next
}
