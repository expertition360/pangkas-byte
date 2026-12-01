import type { ResultFilter, ResultTreeWindow } from '../domain/result-model'

export type ExplorerViewMode = 'tree' | 'list'

/** Show the hierarchy for All and flat matching findings for targeted filters. */
export function defaultExplorerViewForFilter(
  filter: ResultFilter,
): ExplorerViewMode {
  return filter === 'all' ? 'tree' : 'list'
}

/** The Explorer keeps the request identity separate from its page number. */
export function explorerTreeCacheIdentity(
  scanKey: string,
  filter: ResultFilter,
  expandedPaths: ReadonlyArray<string>,
  selectionVersion: number,
): string {
  return JSON.stringify([
    scanKey,
    filter,
    [...new Set(expandedPaths)].sort(),
    selectionVersion,
  ])
}

export function explorerTreePageCacheKey(
  identity: string,
  pageIndex: number,
): string {
  return JSON.stringify([identity, pageIndex])
}

export function explorerListCacheIdentity(
  scanKey: string,
  filter: ResultFilter,
): string {
  return JSON.stringify([scanKey, filter])
}

export function explorerListPageCacheKey(
  identity: string,
  pageIndex: number,
): string {
  return JSON.stringify([identity, pageIndex])
}

/** Return the item's parent folder relative to the scan root, or null at root. */
export function relativeParentDisplay(
  path: string,
  rootPath: string,
): string | null {
  const lastSlash = Math.max(path.lastIndexOf('/'), path.lastIndexOf('\\'))
  if (lastSlash < 0) return null
  const rawParent =
    lastSlash === 0 ? path.slice(0, 1) : path.slice(0, lastSlash)
  const parent = /^[A-Za-z]:$/.test(rawParent) ? `${rawParent}\\` : rawParent
  const separator =
    rootPath.includes('\\') && !rootPath.includes('/') ? '\\' : '/'
  const isDriveRoot = /^[A-Za-z]:\\$/.test(rootPath)
  const normalizedRoot =
    rootPath === '/' || isDriveRoot ? rootPath : rootPath.replace(/[/\\]+$/, '')
  const caseInsensitive = separator === '\\'
  const compareParent = caseInsensitive ? parent.toLowerCase() : parent
  const compareRoot = caseInsensitive
    ? normalizedRoot.toLowerCase()
    : normalizedRoot
  if (compareParent === compareRoot) return null
  const prefix = normalizedRoot.endsWith(separator)
    ? normalizedRoot
    : `${normalizedRoot}${separator}`
  const comparePrefix = caseInsensitive ? prefix.toLowerCase() : prefix
  if (compareParent.startsWith(comparePrefix)) {
    const relative = parent.slice(prefix.length)
    return relative.length === 0 ? null : relative
  }
  return parent
}

export interface ExplorerTreeCacheEntry {
  key: string
  value: ResultTreeWindow
}
