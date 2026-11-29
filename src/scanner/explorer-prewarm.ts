import type {
  ResultFilter,
  ResultSelection,
  ResultTreeChildrenQuery,
  ResultTreeQuery,
  ResultTreeWindow,
} from '../domain/result-model'

/** Largest visible folders warmed when a fresh tree window becomes ready. */
export const EXPLORER_PREWARM_FOLDER_LIMIT = 4
/** Trailing debounce before a hovered or keyboard-focused folder is warmed. */
export const EXPLORER_PREWARM_HOVER_DELAY_MS = 140
/** Bound on remembered warm decisions so rapid navigation cannot grow memory. */
export const EXPLORER_PREWARM_KEY_LIMIT = 32

/** Stable key for one speculative layout, selection, and page combination. */
export function explorerPrewarmKey(
  filter: ResultFilter,
  expandedPaths: ReadonlyArray<string>,
  pageIndex: number,
  selection: ResultSelection,
): string {
  return JSON.stringify([
    filter,
    [...new Set(expandedPaths)].sort(),
    pageIndex,
    selection.matchingFilters,
    selection.includedPaths,
    selection.excludedPaths,
  ])
}

/** Stable key for child-page warming independent of cleanup selection. */
export function explorerChildrenPrewarmKey(
  filter: ResultFilter,
  expandedPaths: ReadonlyArray<string>,
  pageIndex: number,
): string {
  return JSON.stringify([filter, [...new Set(expandedPaths)].sort(), pageIndex])
}

export function explorerWindowQuery(
  window: ResultTreeWindow,
  selection: ResultSelection,
  pageIndex: number,
  revealPath: string | null = null,
): ResultTreeQuery {
  return {
    filter: window.filter,
    expandedPaths: [...window.expandedPaths],
    pageIndex,
    selection,
    revealPath,
  }
}

export interface ExplorerPrewarmPlan {
  windowQueries: ResultTreeQuery[]
  childrenQueries: ResultTreeChildrenQuery[]
}

/**
 * Warm the neighboring pages of the current layout plus the child pages of the
 * largest visible folders. The folder prefix is intentionally small: the
 * scheduler and resident budget own the rest.
 */
export function explorerInitialPrewarmPlan(
  window: ResultTreeWindow,
  selection: ResultSelection,
  folderLimit = EXPLORER_PREWARM_FOLDER_LIMIT,
): ExplorerPrewarmPlan {
  const windowQueries: ResultTreeQuery[] = []
  for (const pageIndex of [window.pageIndex - 1, window.pageIndex + 1]) {
    if (
      pageIndex >= 0 &&
      pageIndex < window.pageCount &&
      pageIndex !== window.pageIndex
    ) {
      windowQueries.push(explorerWindowQuery(window, selection, pageIndex))
    }
  }

  const expanded = new Set(window.expandedPaths)
  const childrenQueries: ResultTreeChildrenQuery[] = []
  for (const row of window.rows) {
    if (childrenQueries.length >= folderLimit) break
    if (row.kind === 'dir' && row.hasChildren && !expanded.has(row.path)) {
      childrenQueries.push({
        parentPath: row.path,
        filter: window.filter,
        pageIndex: 0,
      })
    }
  }

  return { windowQueries, childrenQueries }
}

/**
 * The layout a user requests by hovering or focusing one collapsed folder.
 * Returns null when the folder is already expanded or is the scan root.
 */
export function explorerExpansionPrewarmQuery(
  window: ResultTreeWindow,
  path: string,
  selection: ResultSelection,
): ResultTreeQuery | null {
  if (path === window.root.path || window.expandedPaths.includes(path)) {
    return null
  }
  return {
    filter: window.filter,
    expandedPaths: [...new Set([...window.expandedPaths, path])].sort(),
    pageIndex: window.pageIndex,
    selection,
    revealPath: null,
  }
}
