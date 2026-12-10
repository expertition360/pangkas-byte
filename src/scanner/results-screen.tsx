import { useEffect, useMemo, useRef, useState } from 'react'
import {
  ArrowsOutSimple,
  CaretRight,
  Clock,
  File,
  Folder,
  FolderOpen,
  HardDrives,
  ListBullets,
  TreeStructure,
} from '@phosphor-icons/react'
import type {
  HierarchicalTreemapView,
  TreemapDetail,
} from '../domain/hierarchical-treemap'
import type {
  ResultPage,
  ResultRow,
  ResultSelection,
  ResultSelectionView,
  ResultSummary,
  ResultTreeRow,
  ResultTreeSelectionStatus,
  ResultTreeWindow,
} from '../domain/result-model'
import { RESULTS_PAGE_SIZE } from '../domain/results-window'
import type { TriageItem } from '../domain/gateway'
import {
  ExplorerItemDetails,
  type ExplorerDetailsRow,
} from './explorer-details'
import {
  explorerListPageCacheKey,
  explorerTreePageCacheKey,
  relativeParentDisplay,
  type ExplorerViewMode,
} from './explorer-tree'
import { formatBytes } from './format-bytes'
import { ReceiptDrawer } from './receipt-dialog'
import {
  FILTERS,
  LoadingSpinner,
  type Filter,
  type ResultMetadata,
} from './scanner-shared'
import { TreeSizeTreemap } from './treemap-panel'
import {
  EXPLORER_ROW_HEIGHT,
  EXPLORER_ROW_HEIGHT_COARSE,
  EXPLORER_ROW_HEIGHT_VARIABLE,
  RESULT_TABLE_HEADER_HEIGHT,
  VIRTUAL_OVERSCAN,
  getBoundedScrollWindow,
  getVirtualRange,
  pageIndexForRow,
  rebaseBoundedScrollPosition,
  resolveExplorerRowHeight,
} from './virtual-window'

type ExplorerSafetyState = 'safe' | 'review' | 'context' | 'viewonly' | 'root'

interface ExplorerSafetyLabel {
  text: string
  state: ExplorerSafetyState
}

/** About three seconds of frames: enough for a reveal window to settle. */
const REVEAL_FOCUS_MAX_ATTEMPTS = 180

export function ResultsScreen(props: {
  summary: ResultSummary
  sandboxed?: boolean
  filter: Filter
  onFilter: (filter: Filter) => void
  explorerView: ExplorerViewMode
  onExplorerView: (view: ExplorerViewMode) => void
  treeWindow: ResultTreeWindow | null
  treeWindowCache: ReadonlyMap<string, ResultTreeWindow>
  treeCacheIdentity: string
  treeCacheVersion: number
  treePending: boolean
  treeError: string | null
  listPage: ResultPage | null
  listPageCache: ReadonlyMap<string, ResultPage>
  listCacheIdentity: string
  listCacheVersion: number
  listPending: boolean
  listError: string | null
  focusReveal: boolean
  revealPath: string | null
  onRevealComplete: (path: string) => void
  onLoadTreePage: (
    pageIndex: number,
    activatePage?: boolean,
  ) => Promise<ResultTreeWindow | null>
  onLoadListPage: (
    pageIndex: number,
    activatePage?: boolean,
  ) => Promise<ResultPage | null>
  onRetryTree: () => void
  onRetryList: () => void
  onToggleExpanded: (path: string) => void
  onRevealPath: (path: string) => void
  onShowInTree: (path: string) => void
  onPrewarmFolder: (path: string) => void
  selection: ResultSelection
  selectionView: ResultSelectionView
  selectionStatusByPath: ReadonlyMap<string, ResultTreeSelectionStatus>
  selectionPending: boolean
  onToggle: (row: ResultRow | ResultTreeRow, checked?: boolean) => void
  onSelectCurrentWindow: (
    rows: ReadonlyArray<ResultRow | ResultTreeRow>,
    checked: boolean,
  ) => void
  onSelectAllMatching: () => void
  onToggleMatchingFilter: (
    filter: Filter,
    checked: boolean,
    loadedPaths?: ReadonlyArray<string>,
  ) => void
  onSelectSafeToClean: () => void
  onClearSelection: () => void
  onDeselectParent: (path: string) => void
  reviewPending: boolean
  selectionNotice: string | null
  metadata: ResultMetadata
  cleanupAuthorized: boolean
  onOpenReview: () => void
  reviewError: string | null
  onRetryReview: () => void
  gaps: Array<{ path: string; status: string }>
  gapTotal: number
  treemap: HierarchicalTreemapView
  treemapDetail: TreemapDetail
  treemapPending: boolean
  onTreemapNavigate: (path: string, focusExplorer?: boolean) => void
  onTreemapDetail: (detail: TreemapDetail) => void
  receipt: TriageItem | null
  receiptPending: boolean
  error: string | null
  onDismissError: () => void
  onOpenReceipt: (path: string) => void
  onCloseReceipt: () => void
  onCleanReviewItem: (item: TriageItem) => void
  cleanupPending: boolean
  onScanAgain: () => void
  onBackToStart: () => void
}) {
  const [showGaps, setShowGaps] = useState(false)
  const tableScrollRef = useRef<HTMLDivElement>(null)
  const pageSelectionRef = useRef<HTMLInputElement>(null)
  const [tableScrollTop, setTableScrollTop] = useState(0)
  const [tableViewportHeight, setTableViewportHeight] = useState(0)
  const [tableWindowStart, setTableWindowStart] = useState(0)
  const tableWindowStartRef = useRef(0)
  const handleTableScrollRef = useRef<
    ((element: HTMLDivElement) => void) | null
  >(null)
  const [focusedPath, setFocusedPath] = useState<string | null>(null)
  const detailsRef = useRef<HTMLElement>(null)
  const revealPathRef = useRef<string | null>(props.revealPath)
  revealPathRef.current = props.revealPath
  const [rowHeight, setRowHeight] = useState(EXPLORER_ROW_HEIGHT)
  const scanRootPath =
    props.treemap.ancestors[0]?.path ?? props.treemap.rootPath
  const isList = props.explorerView === 'list'
  const tree = props.treeWindow
  const list = props.listPage
  const activePending = isList ? props.listPending : props.treePending
  const activeError = isList ? props.listError : props.treeError
  const activeCacheIdentity = isList
    ? props.listCacheIdentity
    : props.treeCacheIdentity
  const totalTableRows = isList
    ? list === null
      ? 0
      : list.total
    : tree === null
      ? 0
      : tree.total + 1
  const tableWindow = getBoundedScrollWindow(totalTableRows, rowHeight)
  const effectiveTableWindowStart = Math.min(
    tableWindowStart,
    Math.max(0, totalTableRows - tableWindow.physicalRows),
  )
  const tableViewportContentHeight = Math.max(
    0,
    tableViewportHeight - RESULT_TABLE_HEADER_HEIGHT,
  )

  const expandedSet = useMemo(
    () => new Set(tree?.expandedPaths ?? []),
    [tree?.expandedPaths],
  )

  const pathToLogicalIndex = useMemo(() => {
    const indexByPath = new Map<string, number>()
    if (isList) {
      if (list === null) return indexByPath
      for (const [key, cached] of props.listPageCache) {
        if (
          key !==
          explorerListPageCacheKey(props.listCacheIdentity, cached.pageIndex)
        ) {
          continue
        }
        const base = cached.pageIndex * RESULTS_PAGE_SIZE
        for (let i = 0; i < cached.rows.length; i += 1) {
          indexByPath.set(cached.rows[i].path, base + i)
        }
      }
      const activeBase = list.pageIndex * RESULTS_PAGE_SIZE
      for (let i = 0; i < list.rows.length; i += 1) {
        indexByPath.set(list.rows[i].path, activeBase + i)
      }
      return indexByPath
    }
    if (tree === null) return indexByPath
    indexByPath.set(tree.root.path, 0)
    for (const [key, cached] of props.treeWindowCache) {
      if (
        key !==
        explorerTreePageCacheKey(props.treeCacheIdentity, cached.pageIndex)
      ) {
        continue
      }
      const base = cached.pageIndex * RESULTS_PAGE_SIZE + 1
      for (let i = 0; i < cached.rows.length; i += 1) {
        indexByPath.set(cached.rows[i].path, base + i)
      }
    }
    const activeBase = tree.pageIndex * RESULTS_PAGE_SIZE + 1
    for (let i = 0; i < tree.rows.length; i += 1) {
      indexByPath.set(tree.rows[i].path, activeBase + i)
    }
    return indexByPath
  }, [
    isList,
    list,
    props.listCacheIdentity,
    props.listCacheVersion,
    props.listPageCache,
    props.treeCacheIdentity,
    props.treeCacheVersion,
    props.treeWindowCache,
    tree,
  ])

  function logicalIndexForPath(path: string): number | null {
    return pathToLogicalIndex.get(path) ?? null
  }

  function rowAt(rowIndex: number): ResultTreeRow | undefined {
    if (tree === null || rowIndex < 0 || rowIndex >= tree.total + 1) {
      return undefined
    }
    if (rowIndex === 0) return tree.root
    const childIndex = rowIndex - 1
    const targetPageIndex = pageIndexForRow(childIndex, RESULTS_PAGE_SIZE)
    const targetPage =
      props.treeWindowCache.get(
        explorerTreePageCacheKey(props.treeCacheIdentity, targetPageIndex),
      ) ?? (targetPageIndex === tree.pageIndex ? tree : undefined)
    return targetPage?.rows[childIndex - targetPageIndex * RESULTS_PAGE_SIZE]
  }

  function listRowAt(rowIndex: number): ResultRow | undefined {
    if (list === null || rowIndex < 0 || rowIndex >= list.total) {
      return undefined
    }
    const targetPageIndex = pageIndexForRow(rowIndex, RESULTS_PAGE_SIZE)
    const targetPage =
      props.listPageCache.get(
        explorerListPageCacheKey(props.listCacheIdentity, targetPageIndex),
      ) ?? (targetPageIndex === list.pageIndex ? list : undefined)
    return targetPage?.rows[rowIndex - targetPageIndex * RESULTS_PAGE_SIZE]
  }

  function listRowDetails(row: ResultRow): ExplorerDetailsRow {
    const status = props.selectionStatusByPath.get(row.path)
    return {
      path: row.path,
      name: row.name,
      verdict: row.verdict,
      large: row.large,
      stale: row.stale,
      reason: row.reason,
      visible: true,
      contextOnly: false,
      deletionAuthorized: row.deletionAuthorized,
      childrenComplete: true,
      omittedChildrenCount: 0,
      omittedChildrenBytes: 0,
      includedByPath: status?.includedByPath ?? null,
      includedByName: status?.includedByName ?? null,
    }
  }

  const visibleRange = getVirtualRange(
    tableWindow.physicalRows,
    tableScrollTop,
    tableViewportContentHeight,
    rowHeight,
    0,
  )
  const visibleTreeRows: ResultTreeRow[] = []
  const visibleListRows: ResultRow[] = []
  for (
    let rowIndex = visibleRange.start;
    rowIndex < visibleRange.end;
    rowIndex += 1
  ) {
    const logical = effectiveTableWindowStart + rowIndex
    if (isList) {
      const row = listRowAt(logical)
      if (row !== undefined) visibleListRows.push(row)
    } else {
      const row = rowAt(logical)
      if (row !== undefined) visibleTreeRows.push(row)
    }
  }
  const visibleWindowRows: ReadonlyArray<ResultRow | ResultTreeRow> = isList
    ? visibleListRows
    : visibleTreeRows
  const selectableWindowRows: ReadonlyArray<ResultRow | ResultTreeRow> = isList
    ? visibleListRows.filter((row) => row.deletionAuthorized)
    : visibleTreeRows.filter((row) => row.selectable)
  const focusedIndex =
    focusedPath === null ? null : logicalIndexForPath(focusedPath)
  const focusedDetailsRow: ExplorerDetailsRow | null = isList
    ? focusedIndex === null
      ? null
      : (() => {
          const item = listRowAt(focusedIndex)
          return item === undefined ? null : listRowDetails(item)
        })()
    : ((focusedIndex === null ? undefined : rowAt(focusedIndex)) ?? null)
  const activeFilterLabel =
    FILTERS.find(([value]) => value === props.filter)?.[1] ?? 'Matching'
  const filterSelectsAllPages = props.filter !== 'all'
  const filterMatchedAllPages =
    filterSelectsAllPages &&
    (props.selection.matchingFilters.includes(props.filter) ||
      props.selection.matchingFilters.includes('all'))
  const safeMatchedAllPages =
    props.selection.matchingFilters.includes('safe') ||
    props.selection.matchingFilters.includes('all')
  const safeFullySelected =
    safeMatchedAllPages &&
    props.summary.safe > 0 &&
    props.selection.excludedPaths.length === 0
  const rootLogicalBytes = tree?.root.logicalBytes ?? props.treemap.logicalBytes
  const loadedFilterPaths = useMemo(() => {
    const paths = new Set<string>()
    if (isList) {
      if (list !== null) {
        for (const row of list.rows) paths.add(row.path)
      }
      for (const [key, cached] of props.listPageCache) {
        if (
          key !==
          explorerListPageCacheKey(props.listCacheIdentity, cached.pageIndex)
        ) {
          continue
        }
        for (const row of cached.rows) paths.add(row.path)
      }
      return [...paths]
    }
    if (tree !== null) {
      for (const row of tree.rows) {
        if (row.selectable) paths.add(row.path)
      }
    }
    for (const [key, cached] of props.treeWindowCache) {
      if (
        key !==
        explorerTreePageCacheKey(props.treeCacheIdentity, cached.pageIndex)
      ) {
        continue
      }
      for (const row of cached.rows) {
        if (row.selectable) paths.add(row.path)
      }
    }
    return [...paths]
  }, [
    isList,
    list,
    props.listCacheIdentity,
    props.listCacheVersion,
    props.listPageCache,
    props.treeCacheIdentity,
    props.treeCacheVersion,
    props.treeWindowCache,
    tree,
  ])

  const selectedWindowCount = isList
    ? visibleListRows
        .filter((row) => row.deletionAuthorized)
        .reduce((count, row) => {
          const status = props.selectionStatusByPath.get(row.path)
          const optimisticSelected =
            status === undefined &&
            filterMatchedAllPages &&
            props.selection.excludedPaths.length === 0
          const state =
            status?.state ?? (optimisticSelected ? 'selected' : 'unselected')
          return count + (state === 'selected' || state === 'included' ? 1 : 0)
        }, 0)
    : visibleTreeRows
        .filter((row) => row.selectable)
        .reduce((count, row) => {
          const state = row.selectionState
          return count + (state === 'selected' || state === 'included' ? 1 : 0)
        }, 0)
  const windowHasMixedSelection = isList
    ? visibleListRows
        .filter((row) => row.deletionAuthorized)
        .some(
          (row) => props.selectionStatusByPath.get(row.path)?.state === 'mixed',
        )
    : visibleTreeRows
        .filter((row) => row.selectable)
        .some((row) => row.selectionState === 'mixed')
  const windowFullySelected =
    selectableWindowRows.length > 0 &&
    selectedWindowCount === selectableWindowRows.length
  const windowPartiallySelected =
    windowHasMixedSelection || (selectedWindowCount > 0 && !windowFullySelected)

  const tableRange = getVirtualRange(
    tableWindow.physicalRows,
    tableScrollTop,
    tableViewportContentHeight,
    rowHeight,
    VIRTUAL_OVERSCAN,
  )
  const totalReportedItems = isList
    ? list === null
      ? 0
      : list.total
    : tree === null
      ? 0
      : tree.total
  const headerFullySelected = filterSelectsAllPages
    ? totalReportedItems > 0 &&
      (filterMatchedAllPages
        ? props.selection.excludedPaths.length === 0
        : selectableWindowRows.length === totalReportedItems &&
          windowFullySelected)
    : windowFullySelected
  const headerPartiallySelected = filterSelectsAllPages
    ? totalReportedItems > 0 &&
      !headerFullySelected &&
      (filterMatchedAllPages
        ? props.selectionView.summary.selectedCount > 0
        : windowPartiallySelected || selectedWindowCount > 0)
    : windowPartiallySelected
  const firstVisibleLogical = effectiveTableWindowStart + visibleRange.start
  const lastVisibleLogical = effectiveTableWindowStart + visibleRange.end - 1
  const visibleFrom =
    totalReportedItems === 0
      ? 0
      : isList
        ? Math.min(totalReportedItems, firstVisibleLogical + 1)
        : Math.min(totalReportedItems, Math.max(1, firstVisibleLogical))
  const visibleTo =
    totalReportedItems === 0
      ? 0
      : isList
        ? Math.min(totalReportedItems, Math.max(0, lastVisibleLogical + 1))
        : Math.min(totalReportedItems, Math.max(0, lastVisibleLogical))

  useEffect(() => {
    if (pageSelectionRef.current !== null) {
      pageSelectionRef.current.indeterminate = headerPartiallySelected
    }
  }, [headerPartiallySelected])

  useEffect(() => {
    const element = tableScrollRef.current
    if (element === null) return
    const updateMetrics = (): void => {
      // Read the painted scroll position back: the browser clamps programmatic
      // scrolls when the content fits or reaches an edge.
      handleTableScrollRef.current?.(element)
    }
    updateMetrics()
    if (!('ResizeObserver' in globalThis)) return
    const observer = new globalThis.ResizeObserver(updateMetrics)
    observer.observe(element)
    return () => observer.disconnect()
  }, [])

  // The stylesheet owns the painted row height. Read it back so virtual
  // offsets and rendered rows agree at every pointer precision.
  useEffect(() => {
    const prefersCoarsePointer = (): boolean =>
      'matchMedia' in window && window.matchMedia('(pointer: coarse)').matches
    const updateRowHeight = (): void => {
      const element = tableScrollRef.current
      if (element === null) {
        setRowHeight(
          prefersCoarsePointer()
            ? EXPLORER_ROW_HEIGHT_COARSE
            : EXPLORER_ROW_HEIGHT,
        )
        return
      }
      setRowHeight(
        resolveExplorerRowHeight(
          window
            .getComputedStyle(element)
            .getPropertyValue(EXPLORER_ROW_HEIGHT_VARIABLE),
          prefersCoarsePointer(),
        ),
      )
    }
    updateRowHeight()
    if (!('matchMedia' in window)) return
    const media = window.matchMedia('(pointer: coarse)')
    media.addEventListener('change', updateRowHeight)
    return () => media.removeEventListener('change', updateRowHeight)
  }, [])

  useEffect(() => {
    tableWindowStartRef.current = 0
    setTableWindowStart(0)
    tableScrollRef.current?.scrollTo({ top: 0 })
    setTableScrollTop(0)
  }, [props.explorerView, props.filter])

  useEffect(() => {
    if (isList) {
      if (list === null) return
      const firstPath = list.rows[0]?.path ?? null
      if (focusedPath === null || !pathToLogicalIndex.has(focusedPath)) {
        setFocusedPath(firstPath)
      }
      return
    }
    if (props.treeWindow === null) return
    if (focusedPath === null) {
      setFocusedPath(props.treeWindow.root.path)
      return
    }
    if (!pathToLogicalIndex.has(focusedPath)) {
      setFocusedPath(props.treeWindow.root.path)
    }
  }, [focusedPath, isList, list, pathToLogicalIndex, props.treeWindow])

  function requestVisiblePagesForRange(
    scrollTop: number,
    windowStart = tableWindowStartRef.current,
  ): void {
    if (isList) {
      if (list === null || list.total === 0) return
      const range = getVirtualRange(
        tableWindow.physicalRows,
        Math.max(0, scrollTop),
        tableViewportContentHeight,
        rowHeight,
        VIRTUAL_OVERSCAN,
      )
      if (range.end <= range.start) return
      const firstLogicalRow = windowStart + range.start
      const lastLogicalRow = windowStart + range.end - 1
      const firstPage = pageIndexForRow(firstLogicalRow, RESULTS_PAGE_SIZE)
      const lastPage = Math.min(
        list.pageCount - 1,
        pageIndexForRow(lastLogicalRow, RESULTS_PAGE_SIZE),
      )
      for (let pageIndex = firstPage; pageIndex <= lastPage; pageIndex += 1) {
        const cacheKey = explorerListPageCacheKey(
          props.listCacheIdentity,
          pageIndex,
        )
        if (props.listPageCache.has(cacheKey) || list.pageIndex === pageIndex) {
          continue
        }
        void props.onLoadListPage(pageIndex, false)
      }
      return
    }
    if (
      tree === null ||
      tree.total === 0 ||
      tree.filter !== props.filter ||
      tree.reveal !== null
    ) {
      return
    }
    const range = getVirtualRange(
      tableWindow.physicalRows,
      Math.max(0, scrollTop),
      tableViewportContentHeight,
      rowHeight,
      VIRTUAL_OVERSCAN,
    )
    if (range.end <= 1) return
    const firstLogicalRow = windowStart + range.start
    const lastLogicalRow = windowStart + range.end - 1
    const firstChild = Math.max(0, firstLogicalRow - 1)
    const lastChild = Math.max(0, lastLogicalRow - 1)
    const firstPage = pageIndexForRow(firstChild, RESULTS_PAGE_SIZE)
    const lastPage = Math.min(
      tree.pageCount - 1,
      pageIndexForRow(lastChild, RESULTS_PAGE_SIZE),
    )
    for (let pageIndex = firstPage; pageIndex <= lastPage; pageIndex += 1) {
      const cacheKey = explorerTreePageCacheKey(
        props.treeCacheIdentity,
        pageIndex,
      )
      if (
        props.treeWindowCache.has(cacheKey) ||
        (tree.pageIndex === pageIndex && tree.filter === props.filter)
      ) {
        continue
      }
      void props.onLoadTreePage(pageIndex, false)
    }
  }

  function scrollLogicalIndexIntoView(logicalIndex: number): void {
    const maxStart = Math.max(0, totalTableRows - tableWindow.physicalRows)
    const nextStart = Math.min(
      maxStart,
      Math.max(0, logicalIndex - Math.floor(tableWindow.physicalRows / 3)),
    )
    const nextScrollTop = Math.max(0, (logicalIndex - nextStart) * rowHeight)
    tableWindowStartRef.current = nextStart
    setTableWindowStart(nextStart)
    const element = tableScrollRef.current
    if (element === null) {
      setTableScrollTop(nextScrollTop)
      return
    }
    element.scrollTop = nextScrollTop
    // The browser may clamp the request to the painted range; re-sync the
    // bookkeeping from the actual position instead of the requested offset.
    handleTableScroll(element)
  }

  function handleTableScroll(element: HTMLDivElement): void {
    const viewportHeight = Math.max(
      0,
      element.clientHeight - RESULT_TABLE_HEADER_HEIGHT,
    )
    const position = rebaseBoundedScrollPosition(
      totalTableRows,
      rowHeight,
      tableWindowStartRef.current,
      element.scrollTop,
      viewportHeight,
    )
    if (position.logicalStart !== tableWindowStartRef.current) {
      tableWindowStartRef.current = position.logicalStart
      setTableWindowStart(position.logicalStart)
    }
    if (element.scrollTop !== position.scrollTop) {
      element.scrollTop = position.scrollTop
    }
    setTableScrollTop(position.scrollTop)
    setTableViewportHeight(element.clientHeight)
    requestVisiblePagesForRange(position.scrollTop, position.logicalStart)
  }

  // The resize observer always calls the latest scroll bookkeeping.
  handleTableScrollRef.current = handleTableScroll

  /**
   * Explicit Details entry: focus the inspector dock and, on scrollable
   * viewports, scroll just enough so its actions sit clear of the footer.
   */
  function revealDetails(): void {
    const element = detailsRef.current
    if (element === null) return
    element.focus({ preventScroll: true })
    const footer = document.querySelector<HTMLElement>(
      '[data-testid="results-cta-footer"]',
    )
    const rect = element.getBoundingClientRect()
    const visibleBottom =
      footer?.getBoundingClientRect().top ?? window.innerHeight
    let delta = 0
    if (rect.bottom > visibleBottom) delta = rect.bottom - visibleBottom
    if (rect.top - delta < 0) delta = rect.top
    if (delta !== 0) window.scrollBy(0, delta)
  }

  useEffect(() => {
    requestVisiblePagesForRange(tableScrollTop)
  }, [
    isList,
    props.listCacheIdentity,
    props.listPage,
    props.listPending,
    props.treeCacheIdentity,
    props.treePending,
    props.treeWindow,
    rowHeight,
    tableViewportHeight,
    tableScrollTop,
    tableWindowStart,
  ])

  useEffect(() => {
    if (isList) return
    const reveal = props.treeWindow?.reveal
    if (reveal === null || reveal === undefined) return
    if (props.revealPath !== reveal.path) return
    if (props.focusReveal) setFocusedPath(reveal.path)
    const logicalIndex =
      reveal.visibleIndex === null ? 0 : reveal.visibleIndex + 1
    if (reveal.visibleIndex !== null) {
      const targetPage = Math.floor(reveal.visibleIndex / RESULTS_PAGE_SIZE)
      if (props.treeWindow?.pageIndex !== targetPage) return
    }
    scrollLogicalIndexIntoView(logicalIndex)
    if (!props.focusReveal) return
    let attempts = 0
    const focusRevealTarget = (): void => {
      // A newer reveal request supersedes this attempt.
      if (revealPathRef.current !== reveal.path) return
      if (
        document.querySelector('[data-testid="app-blocking-loader"]') !== null
      ) {
        window.requestAnimationFrame(focusRevealTarget)
        return
      }
      const candidate = [
        ...(tableScrollRef.current?.querySelectorAll<HTMLElement>(
          '[data-tree-path]',
        ) ?? []),
      ].find((element) => element.dataset.treePath === reveal.path)
      if (candidate === undefined) {
        attempts += 1
        if (attempts < REVEAL_FOCUS_MAX_ATTEMPTS) {
          window.requestAnimationFrame(focusRevealTarget)
        }
        return
      }
      candidate.focus()
      props.onRevealComplete(reveal.path)
    }
    window.requestAnimationFrame(focusRevealTarget)
  }, [
    isList,
    props.focusReveal,
    props.onRevealComplete,
    props.revealPath,
    props.treeWindow?.pageIndex,
    props.treeWindow?.reveal?.path,
    props.treeWindow?.reveal?.visibleIndex,
    tableWindow.physicalRows,
    totalTableRows,
  ])

  function focusPath(path: string): void {
    setFocusedPath(path)
    window.requestAnimationFrame(() => {
      const candidate = [
        ...(tableScrollRef.current?.querySelectorAll<HTMLElement>(
          '[data-tree-path], [data-list-path]',
        ) ?? []),
      ].find(
        (element) =>
          element.dataset.treePath === path ||
          element.dataset.listPath === path,
      )
      candidate?.focus()
    })
  }

  function cachedTreePage(pageIndex: number): ResultTreeWindow | undefined {
    return props.treeWindowCache.get(
      explorerTreePageCacheKey(props.treeCacheIdentity, pageIndex),
    )
  }

  function cachedListPage(pageIndex: number): ResultPage | undefined {
    return props.listPageCache.get(
      explorerListPageCacheKey(props.listCacheIdentity, pageIndex),
    )
  }

  const pendingFocusRef = useRef<{
    logicalIndex: number
    identity: string
  } | null>(null)
  const pendingRefocusRef = useRef<string | null>(null)

  function rememberExpandedFocus(path: string): void {
    pendingRefocusRef.current = path
  }

  function focusLogicalIndex(target: number): void {
    if (target < 0 || target >= totalTableRows) return
    if (isList) {
      if (list === null) return
      const pageIndex = pageIndexForRow(target, RESULTS_PAGE_SIZE)
      scrollLogicalIndexIntoView(target)
      if (
        pageIndex === list.pageIndex ||
        cachedListPage(pageIndex) !== undefined
      ) {
        const row = listRowAt(target)
        if (row !== undefined) {
          pendingFocusRef.current = null
          focusPath(row.path)
          return
        }
      }
      pendingFocusRef.current = {
        logicalIndex: target,
        identity: props.listCacheIdentity,
      }
      void props.onLoadListPage(pageIndex, false)
      return
    }
    if (tree === null) return
    if (target === 0) {
      pendingFocusRef.current = null
      scrollLogicalIndexIntoView(0)
      focusPath(tree.root.path)
      return
    }
    const pageIndex = pageIndexForRow(target - 1, RESULTS_PAGE_SIZE)
    scrollLogicalIndexIntoView(target)
    if (
      pageIndex === tree.pageIndex ||
      cachedTreePage(pageIndex) !== undefined
    ) {
      const row = rowAt(target)
      if (row !== undefined) {
        pendingFocusRef.current = null
        focusPath(row.path)
        return
      }
    }
    pendingFocusRef.current = {
      logicalIndex: target,
      identity: props.treeCacheIdentity,
    }
    void props.onLoadTreePage(pageIndex, false)
  }

  // Focus a queued keyboard destination once its response page arrives.
  useEffect(() => {
    const pending = pendingFocusRef.current
    if (pending === null) return
    if (pending.identity !== activeCacheIdentity) {
      pendingFocusRef.current = null
      return
    }
    const row = isList
      ? listRowAt(pending.logicalIndex)
      : rowAt(pending.logicalIndex)
    if (row === undefined) return
    pendingFocusRef.current = null
    focusPath(row.path)
  }, [
    activeCacheIdentity,
    isList,
    props.listCacheVersion,
    props.listPage,
    props.listPageCache,
    props.treeCacheVersion,
    props.treeWindow,
    props.treeWindowCache,
  ])

  // Keep the expanded row visible and focused after the window reloads.
  useEffect(() => {
    const path = pendingRefocusRef.current
    if (isList || path === null || tree === null) return
    const index = logicalIndexForPath(path)
    if (index === null) return
    pendingRefocusRef.current = null
    scrollLogicalIndexIntoView(index)
    focusPath(path)
  }, [isList, pathToLogicalIndex, tree])

  function moveFocus(path: string, offset: number): void {
    const pending = pendingFocusRef.current
    const base =
      pending !== null && pending.identity === activeCacheIdentity
        ? pending.logicalIndex
        : logicalIndexForPath(path)
    if (base === null) return
    focusLogicalIndex(base + offset)
  }

  function handleTreeRowKeyDown(
    event: React.KeyboardEvent<HTMLTableRowElement>,
    item: ResultTreeRow,
  ): void {
    if (event.target !== event.currentTarget) return
    const expanded = item.path === scanRootPath || expandedSet.has(item.path)
    if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
      event.preventDefault()
      moveFocus(item.path, event.key === 'ArrowDown' ? 1 : -1)
      return
    }
    if (event.key === 'ArrowRight' && item.hasChildren) {
      event.preventDefault()
      if (!expanded) {
        rememberExpandedFocus(item.path)
        props.onToggleExpanded(item.path)
        return
      }
      const base = logicalIndexForPath(item.path)
      if (base !== null) focusLogicalIndex(base + 1)
      return
    }
    if (event.key === 'ArrowLeft') {
      event.preventDefault()
      if (item.path === scanRootPath) return
      if (expanded) {
        rememberExpandedFocus(item.path)
        props.onToggleExpanded(item.path)
      } else if (item.parentPath !== null) {
        const parentIndex = logicalIndexForPath(item.parentPath)
        if (parentIndex !== null) focusLogicalIndex(parentIndex)
        else props.onRevealPath(item.parentPath)
      }
      return
    }
    if (event.key === 'Enter' && item.kind === 'dir') {
      event.preventDefault()
      if (props.treemap.rootPath !== item.path) {
        props.onTreemapNavigate(item.path, false)
      }
      return
    }
    if (event.key === ' ' && item.selectable) {
      event.preventDefault()
      props.onToggle(
        item,
        item.selectionState === 'included'
          ? true
          : item.selectionState !== 'selected',
      )
    }
  }

  function handleListRowKeyDown(
    event: React.KeyboardEvent<HTMLTableRowElement>,
    item: ResultRow,
  ): void {
    if (event.target !== event.currentTarget) return
    if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
      event.preventDefault()
      moveFocus(item.path, event.key === 'ArrowDown' ? 1 : -1)
      return
    }
    if (event.key === 'Enter' && item.kind === 'dir') {
      event.preventDefault()
      if (props.treemap.rootPath !== item.path) {
        props.onTreemapNavigate(item.path, false)
      }
      return
    }
    if (event.key === ' ' && item.deletionAuthorized) {
      event.preventDefault()
      const state =
        props.selectionStatusByPath.get(item.path)?.state ?? 'unselected'
      props.onToggle(item, state === 'included' ? true : state !== 'selected')
    }
  }

  function kindIcon(item: ResultTreeRow, expanded: boolean) {
    if (item.path === scanRootPath) return <HardDrives aria-hidden="true" />
    if (item.kind !== 'dir') return <File aria-hidden="true" />
    return expanded ? (
      <FolderOpen aria-hidden="true" />
    ) : (
      <Folder aria-hidden="true" />
    )
  }

  function safetyLabel(item: ResultTreeRow): ExplorerSafetyLabel {
    if (item.path === scanRootPath) return { text: 'Root', state: 'root' }
    if (item.contextOnly) return { text: 'Context', state: 'context' }
    if (!item.visible) return { text: 'View only', state: 'viewonly' }
    return {
      text: item.verdict === 'safe' ? 'Safe' : 'Review',
      state: item.verdict,
    }
  }

  function renderTreeRow(item: ResultTreeRow, rowIndex: number) {
    const expanded = item.path === scanRootPath || expandedSet.has(item.path)
    const selected =
      item.selectionState === 'selected' || item.selectionState === 'included'
    const mixed = item.selectionState === 'mixed'
    const includedBy = item.includedByName ?? item.includedByPath
    const selectable = props.cleanupAuthorized && item.selectable
    const safety = safetyLabel(item)
    const sizeSharePct =
      item.path === scanRootPath
        ? 100
        : Math.min(100, Math.max(0, item.percentOfParent ?? 0))
    return (
      <tr
        key={item.path}
        data-testid="triage-row"
        data-tree-path={item.path}
        data-kind={item.kind}
        data-selected={selected}
        data-selection-state={item.selectionState}
        aria-rowindex={rowIndex + 2}
        aria-level={item.depth + 1}
        aria-expanded={item.hasChildren ? expanded : undefined}
        aria-label={`${item.name}. Full path: ${item.path}. ${item.verdict === 'safe' ? 'Safe to clean.' : 'Review first.'} ${item.reason}${item.path === scanRootPath ? ' Scan root.' : item.contextOnly ? ' Context ancestor. Contains matching items.' : ''}${item.deletionAuthorized ? '' : ' Cleanup unavailable because this path was not authorized by the scan.'}${includedBy === null ? '' : ` Included via ${includedBy}.`}`}
        tabIndex={focusedPath === item.path ? 0 : -1}
        onFocus={() => {
          setFocusedPath(item.path)
          if (item.kind === 'dir' && item.hasChildren && !expanded) {
            props.onPrewarmFolder(item.path)
          }
        }}
        onMouseEnter={() => {
          if (item.kind === 'dir' && item.hasChildren && !expanded) {
            props.onPrewarmFolder(item.path)
          }
        }}
        onClick={(event) => {
          if (
            event.target instanceof Element &&
            event.target.closest('button, input, a, select') !== null
          ) {
            return
          }
          setFocusedPath(item.path)
          event.currentTarget.focus({ preventScroll: true })
          if (item.kind === 'dir' && props.treemap.rootPath !== item.path) {
            props.onTreemapNavigate(item.path, false)
          }
        }}
        onKeyDown={(event) => handleTreeRowKeyDown(event, item)}
      >
        <td className="pb-explorer-select">
          {item.selectable || item.selectionState === 'included' ? (
            <input
              type="checkbox"
              checked={selected}
              ref={(input) => {
                if (input !== null) input.indeterminate = mixed
              }}
              aria-checked={mixed ? 'mixed' : selected}
              disabled={
                !selectable ||
                props.reviewPending ||
                props.selectionPending ||
                item.selectionState === 'included'
              }
              onChange={(event) => props.onToggle(item, event.target.checked)}
              aria-label={
                item.selectionState === 'included'
                  ? `${item.name} is included via ${includedBy ?? 'a selected parent'}`
                  : selected
                    ? `Deselect ${item.name}`
                    : `Select ${item.name}`
              }
            />
          ) : (
            <span className="pb-tree-selection-placeholder" aria-hidden="true">
              ·
            </span>
          )}
        </td>
        <td className="pb-explorer-name">
          <span
            className="pb-tree-row-title"
            style={{ paddingLeft: Math.min(item.depth, 6) * 14 }}
          >
            {item.hasChildren && item.path !== scanRootPath ? (
              <button
                type="button"
                className="pb-tree-expander"
                aria-label={`${expanded ? 'Collapse' : 'Expand'} ${item.name}`}
                aria-expanded={expanded}
                onClick={(event) => {
                  event.stopPropagation()
                  rememberExpandedFocus(item.path)
                  props.onToggleExpanded(item.path)
                  focusPath(item.path)
                }}
              >
                <CaretRight
                  className="pb-tree-caret"
                  data-expanded={expanded}
                  aria-hidden="true"
                />
              </button>
            ) : (
              <span
                className="pb-tree-expander-placeholder"
                aria-hidden="true"
              />
            )}
            <span
              className="pb-explorer-kind"
              data-kind={item.path === scanRootPath ? 'root' : item.kind}
              aria-hidden="true"
            >
              {kindIcon(item, expanded)}
            </span>
            <span className="pb-path" title={item.path}>
              {item.name}
            </span>
          </span>
        </td>
        <td className="pb-explorer-safety">
          <span className="pb-safety" data-state={safety.state}>
            {safety.text}
          </span>
          {item.large && (
            <span
              className="pb-flag pb-flag--large"
              title="Large item"
              aria-label="Large item"
            >
              <ArrowsOutSimple aria-hidden="true" />
            </span>
          )}
          {item.stale && (
            <span
              className="pb-flag pb-flag--stale"
              title="Stale item"
              aria-label="Stale item"
            >
              <Clock aria-hidden="true" />
            </span>
          )}
        </td>
        <td
          className="pb-num pb-col-size-cell"
          style={{ backgroundSize: `${sizeSharePct.toFixed(1)}% 2px` }}
        >
          {formatBytes(item.logicalBytes)}
        </td>
        <td
          className="pb-num pb-cleanup-estimate"
          data-testid="cleanup-estimate"
        >
          {formatBytes(item.estimatedCleanupBytes)}
        </td>
      </tr>
    )
  }

  function renderListRow(item: ResultRow, rowIndex: number) {
    const status = props.selectionStatusByPath.get(item.path)
    const optimisticSelected =
      status === undefined &&
      filterMatchedAllPages &&
      item.deletionAuthorized &&
      props.selection.excludedPaths.length === 0
    const selectionState =
      status?.state ?? (optimisticSelected ? 'selected' : 'unselected')
    const selected =
      selectionState === 'selected' || selectionState === 'included'
    const mixed = selectionState === 'mixed'
    const includedBy = status?.includedByName ?? status?.includedByPath ?? null
    const selectable = props.cleanupAuthorized && item.deletionAuthorized
    const relativeParent = relativeParentDisplay(item.path, scanRootPath)
    const sizeSharePct =
      rootLogicalBytes > 0
        ? Math.min(
            100,
            Math.max(0, (item.logicalBytes / rootLogicalBytes) * 100),
          )
        : 0
    return (
      <tr
        key={item.path}
        data-testid="triage-row"
        data-list-path={item.path}
        data-kind={item.kind}
        data-selected={selected}
        data-selection-state={selectionState}
        aria-rowindex={rowIndex + 2}
        aria-label={`${item.name}. Full path: ${item.path}. ${item.verdict === 'safe' ? 'Safe to clean.' : 'Review first.'} ${item.reason}${item.deletionAuthorized ? '' : ' Cleanup unavailable because this path was not authorized by the scan.'}${includedBy === null ? '' : ` Included via ${includedBy}.`}`}
        tabIndex={focusedPath === item.path ? 0 : -1}
        onFocus={() => setFocusedPath(item.path)}
        onClick={(event) => {
          if (
            event.target instanceof Element &&
            event.target.closest('button, input, a, select') !== null
          ) {
            return
          }
          setFocusedPath(item.path)
          event.currentTarget.focus({ preventScroll: true })
          if (item.kind === 'dir' && props.treemap.rootPath !== item.path) {
            props.onTreemapNavigate(item.path, false)
          }
        }}
        onKeyDown={(event) => handleListRowKeyDown(event, item)}
      >
        <td className="pb-explorer-select">
          {item.deletionAuthorized || selectionState === 'included' ? (
            <input
              type="checkbox"
              checked={selected}
              ref={(input) => {
                if (input !== null) input.indeterminate = mixed
              }}
              aria-checked={mixed ? 'mixed' : selected}
              disabled={
                !selectable ||
                props.reviewPending ||
                props.selectionPending ||
                selectionState === 'included'
              }
              onChange={(event) => props.onToggle(item, event.target.checked)}
              aria-label={
                selectionState === 'included'
                  ? `${item.name} is included via ${includedBy ?? 'a selected parent'}`
                  : selected
                    ? `Deselect ${item.name}`
                    : `Select ${item.name}`
              }
            />
          ) : (
            <span className="pb-tree-selection-placeholder" aria-hidden="true">
              ·
            </span>
          )}
        </td>
        <td className="pb-explorer-name">
          <span className="pb-list-row-title">
            <span
              className="pb-explorer-kind"
              data-kind={item.kind}
              aria-hidden="true"
            >
              {item.kind === 'dir' ? (
                <Folder aria-hidden="true" />
              ) : (
                <File aria-hidden="true" />
              )}
            </span>
            <span className="pb-path" title={item.path}>
              {item.name}
            </span>
            {relativeParent !== null && (
              <span className="pb-list-location" title={item.path}>
                {relativeParent}
              </span>
            )}
          </span>
        </td>
        <td className="pb-explorer-safety">
          <span className="pb-safety" data-state={item.verdict}>
            {item.verdict === 'safe' ? 'Safe' : 'Review'}
          </span>
          {item.large && (
            <span
              className="pb-flag pb-flag--large"
              title="Large item"
              aria-label="Large item"
            >
              <ArrowsOutSimple aria-hidden="true" />
            </span>
          )}
          {item.stale && (
            <span
              className="pb-flag pb-flag--stale"
              title="Stale item"
              aria-label="Stale item"
            >
              <Clock aria-hidden="true" />
            </span>
          )}
        </td>
        <td
          className="pb-num pb-col-size-cell"
          style={{ backgroundSize: `${sizeSharePct.toFixed(1)}% 2px` }}
        >
          {formatBytes(item.logicalBytes)}
        </td>
        <td
          className="pb-num pb-cleanup-estimate"
          data-testid="cleanup-estimate"
        >
          {formatBytes(item.estimatedCleanupBytes)}
        </td>
      </tr>
    )
  }

  return (
    <section
      className="pb-workspace pb-workspace--results"
      aria-label="Scan results"
    >
      <div className="pb-results-commandbar" data-testid="results-commandbar">
        <div className="pb-location-context">
          <span className="pb-commandbar-title">Scan results</span>
          <code title={scanRootPath}>{scanRootPath}</code>
        </div>
        <div className="pb-commandbar-actions">
          <button
            type="button"
            className="pb-btn pb-btn--compact"
            onClick={props.onScanAgain}
          >
            Scan again
          </button>
          <button
            type="button"
            className="pb-btn pb-btn--compact"
            onClick={props.onBackToStart}
          >
            Back to start
          </button>
        </div>
      </div>

      <div
        className="pb-results-tools"
        role="toolbar"
        aria-label="Result tools"
      >
        <div className="pb-filters" role="group" aria-label="Filters">
          {FILTERS.map(([value, label]) => (
            <button
              key={value}
              type="button"
              className="pb-chip"
              data-active={props.filter === value}
              aria-pressed={props.filter === value}
              onClick={() => props.onFilter(value)}
            >
              {label}
            </button>
          ))}
        </div>
        <div className="pb-result-summary">
          <span className="pb-summary-counts pb-num">
            {props.summary.total.toLocaleString()} items ·{' '}
            {props.summary.safe.toLocaleString()} safe ·{' '}
            {props.summary.review.toLocaleString()} review
          </span>
          {props.gapTotal > 0 && (
            <button
              type="button"
              className="pb-chip pb-gap-chip"
              data-testid="gaps-badge"
              aria-expanded={showGaps}
              onClick={() => setShowGaps((value) => !value)}
            >
              {props.gapTotal.toLocaleString()} unreadable
            </button>
          )}
          {props.filter === 'all' &&
            props.summary.safe > 0 &&
            !safeFullySelected && (
              <button
                type="button"
                className="pb-chip pb-chip--safe"
                data-testid="select-safe-shortcut"
                disabled={
                  !props.cleanupAuthorized ||
                  props.selectionPending ||
                  props.reviewPending
                }
                onClick={props.onSelectSafeToClean}
              >
                Select safe to clean ({props.summary.safe.toLocaleString()})
              </button>
            )}
          <button
            type="button"
            className="pb-chip"
            data-testid="select-all-matching"
            disabled={
              !props.cleanupAuthorized ||
              props.selectionPending ||
              props.reviewPending
            }
            onClick={props.onSelectAllMatching}
          >
            Select all matching
          </button>
          {(props.selectionView.summary.selectedCount > 0 ||
            props.selection.includedPaths.length > 0 ||
            props.selection.matchingFilters.length > 0) && (
            <button
              type="button"
              className="pb-chip"
              data-testid="clear-selection"
              disabled={props.reviewPending}
              onClick={props.onClearSelection}
            >
              Clear selection
            </button>
          )}
          {props.selection.matchingFilters.length > 0 && (
            <span className="pb-selection-freeze" role="status">
              Across all pages:{' '}
              {FILTERS.filter(([value]) =>
                props.selection.matchingFilters.includes(value),
              )
                .map(([, label]) => label)
                .join(', ')}
            </span>
          )}
          {props.selectionPending && (
            <span className="pb-selection-pending" role="status">
              <LoadingSpinner size="sm" />
              <span>Updating selection…</span>
            </span>
          )}
        </div>
      </div>

      {(props.error !== null ||
        props.reviewError !== null ||
        props.metadata.incomplete ||
        props.metadata.policySkips > 0 ||
        props.metadata.unknownGapTotal > 0 ||
        !props.cleanupAuthorized ||
        props.selectionNotice !== null ||
        props.selectionView.summary.folderCount > 0 ||
        (showGaps && props.gapTotal > 0)) && (
        <div className="pb-results-banners">
          {props.error !== null && (
            <div className="pb-inline-error" role="alert">
              <span>{props.error}</span>
              <button
                type="button"
                className="pb-btn pb-btn--compact"
                onClick={props.onDismissError}
              >
                Dismiss
              </button>
            </div>
          )}
          {props.reviewError !== null && (
            <div
              className="pb-inline-error"
              data-testid="review-load-error"
              role="alert"
            >
              <span>{props.reviewError}</span>
              <button
                type="button"
                className="pb-btn pb-btn--compact"
                disabled={props.reviewPending}
                onClick={props.onRetryReview}
              >
                {props.reviewPending ? 'Retrying review…' : 'Retry review'}
              </button>
            </div>
          )}
          {(props.metadata.incomplete ||
            props.metadata.policySkips > 0 ||
            props.metadata.unknownGapTotal > 0) && (
            <div className="pb-coverage-warning" role="status">
              {props.metadata.incomplete && (
                <strong>
                  Partial results: the scan was cancelled before it finished.
                </strong>
              )}
              {props.metadata.policySkips > 0 && (
                <span>
                  Policy gap: {props.metadata.policySkips.toLocaleString()}{' '}
                  cloud-sync path
                  {props.metadata.policySkips === 1 ? ' was' : 's were'} skipped
                  to avoid blocking on network-backed files.
                </span>
              )}
              {props.metadata.unknownGapTotal > 0 && (
                <span>
                  Totals exclude{' '}
                  {props.metadata.unknownGapTotal.toLocaleString()} unreadable,
                  skipped, or otherwise unknown path
                  {props.metadata.unknownGapTotal === 1 ? '' : 's'}.
                </span>
              )}
            </div>
          )}
          {!props.cleanupAuthorized && (
            <div className="pb-coverage-warning" role="status">
              <strong>Cleanup is disabled for these partial results.</strong>
              <span>
                Finish a new scan to create a fresh cleanup capability.
              </span>
            </div>
          )}
          {props.selectionNotice !== null && (
            <div className="pb-selection-notice" role="status">
              {props.selectionNotice}
            </div>
          )}
          {props.selectionView.summary.folderCount > 0 && (
            <div className="pb-coverage-warning" role="status">
              Selected folders include all their contents, including items
              hidden by filters. Cleanup estimates count each selected folder
              only once.
            </div>
          )}
          {showGaps && props.gapTotal > 0 && (
            <div className="pb-gap-list" data-testid="gaps-list">
              <ul>
                {props.gaps.map((gap) => (
                  <li key={gap.path}>
                    <span className="pb-full-path">{gap.path}</span>
                    <span>{gap.status}</span>
                  </li>
                ))}
              </ul>
              <p className="pb-reason">
                {props.gapTotal > props.gaps.length
                  ? `Showing the first ${props.gaps.length.toLocaleString()} of ${props.gapTotal.toLocaleString()} paths. `
                  : ''}
                {props.sandboxed
                  ? 'Totals exclude these paths. System-protected folders or locations outside your granted folder access remain unreadable.'
                  : 'Totals exclude these paths. Grant Full Disk Access to include them next scan.'}
              </p>
            </div>
          )}
        </div>
      )}

      <div className="pb-results-workspace" data-testid="results-workspace">
        <section
          className="pb-results-pane pb-results-pane--table"
          data-testid="results-table-pane"
          aria-labelledby="results-table-heading"
        >
          <div className="pb-pane-header">
            <div className="pb-pane-heading">
              <h2
                id="results-table-heading"
                data-testid="results-table-heading"
                tabIndex={-1}
              >
                Explorer
              </h2>
              <span className="pb-pane-subtitle">
                {isList
                  ? 'Matching items, largest first'
                  : 'Parent-first, largest first'}
              </span>
            </div>
            <div className="pb-pane-header-tools">
              <div
                className="pb-view-switch"
                role="group"
                aria-label="Explorer view"
              >
                <button
                  type="button"
                  className="pb-view-btn"
                  data-active={props.explorerView === 'tree'}
                  aria-pressed={props.explorerView === 'tree'}
                  onClick={() => props.onExplorerView('tree')}
                >
                  <span className="pb-view-btn-inner">
                    <TreeStructure aria-hidden="true" />
                    <span>Tree</span>
                  </span>
                </button>
                <button
                  type="button"
                  className="pb-view-btn"
                  data-active={props.explorerView === 'list'}
                  aria-pressed={props.explorerView === 'list'}
                  onClick={() => props.onExplorerView('list')}
                >
                  <span className="pb-view-btn-inner">
                    <ListBullets aria-hidden="true" />
                    <span>List</span>
                  </span>
                </button>
              </div>
              {activePending && (
                <span
                  className="pb-local-progress"
                  role="progressbar"
                  aria-label="Loading Explorer rows"
                  aria-valuetext="Loading"
                >
                  <LoadingSpinner size="sm" />
                </span>
              )}
              <div className="pb-results-range pb-num" aria-live="polite">
                {(isList ? list === null : tree === null)
                  ? 'Loading Explorer…'
                  : `${visibleFrom.toLocaleString()}–${visibleTo.toLocaleString()} of ${totalReportedItems.toLocaleString()}`}
                {activePending ? ' · Loading…' : ''}
              </div>
              <button
                type="button"
                className="pb-btn pb-btn--compact pb-details-action"
                data-testid="explorer-details-action"
                aria-keyshortcuts="F2"
                onClick={revealDetails}
              >
                Details
              </button>
            </div>
          </div>

          {props.filter === 'safe' && props.summary.safe > 0 && (
            <div className="pb-safe-bar" data-testid="safe-selection-bar">
              <span className="pb-safe-bar-copy pb-num">
                {safeFullySelected
                  ? `All ${props.summary.safe.toLocaleString()} safe items selected across all pages (${formatBytes(props.selectionView.summary.estimatedCleanupBytes)}).`
                  : safeMatchedAllPages &&
                      props.selection.excludedPaths.length > 0
                    ? `${props.selectionView.summary.selectedCount.toLocaleString()} safe roots selected across all pages (${props.selection.excludedPaths.length.toLocaleString()} excluded).`
                    : `${props.summary.safe.toLocaleString()} safe items across all pages. Select all includes scrolled rows.`}
              </span>
              <div className="pb-safe-bar-actions">
                {safeFullySelected ? (
                  <button
                    type="button"
                    className="pb-btn pb-btn--compact"
                    disabled={props.selectionPending || props.reviewPending}
                    onClick={() =>
                      props.onToggleMatchingFilter(
                        'safe',
                        false,
                        loadedFilterPaths,
                      )
                    }
                  >
                    Deselect all safe
                  </button>
                ) : (
                  <button
                    type="button"
                    className="pb-btn pb-btn--compact pb-btn--safe"
                    disabled={
                      !props.cleanupAuthorized ||
                      props.selectionPending ||
                      props.reviewPending
                    }
                    onClick={() => props.onToggleMatchingFilter('safe', true)}
                  >
                    Select all {props.summary.safe.toLocaleString()} safe items
                  </button>
                )}
              </div>
            </div>
          )}

          {activeError !== null && (
            <div className="pb-inline-error pb-inline-error--pane" role="alert">
              <span>{activeError}</span>
              <button
                type="button"
                className="pb-btn pb-btn--compact"
                disabled={activePending}
                onClick={isList ? props.onRetryList : props.onRetryTree}
              >
                {activePending ? 'Retrying Explorer…' : 'Retry Explorer'}
              </button>
            </div>
          )}

          <div
            className="pb-results-table-scroll"
            ref={tableScrollRef}
            tabIndex={0}
            aria-busy={activePending}
            aria-label="Scrollable Explorer results"
            onKeyDown={(event) => {
              if (event.key === 'F2') {
                event.preventDefault()
                revealDetails()
                return
              }
              if (event.key !== 'Home' && event.key !== 'End') return
              event.preventDefault()
              focusLogicalIndex(
                event.key === 'Home' ? 0 : Math.max(0, totalTableRows - 1),
              )
            }}
            onScroll={(event) => {
              handleTableScroll(event.currentTarget)
            }}
          >
            <table
              className="pb-table"
              role={isList ? 'grid' : 'treegrid'}
              aria-rowcount={totalTableRows + 1}
              aria-colcount={5}
            >
              <thead>
                <tr>
                  <th className="pb-col-select">
                    <input
                      ref={pageSelectionRef}
                      type="checkbox"
                      checked={headerFullySelected}
                      aria-checked={
                        headerPartiallySelected ? 'mixed' : headerFullySelected
                      }
                      disabled={
                        !props.cleanupAuthorized ||
                        props.reviewPending ||
                        props.selectionPending ||
                        (filterSelectsAllPages
                          ? totalReportedItems === 0
                          : selectableWindowRows.length === 0)
                      }
                      onChange={(event) => {
                        if (filterSelectsAllPages) {
                          props.onToggleMatchingFilter(
                            props.filter,
                            event.target.checked,
                            loadedFilterPaths,
                          )
                          return
                        }
                        props.onSelectCurrentWindow(
                          visibleWindowRows,
                          event.target.checked,
                        )
                      }}
                      aria-label={
                        filterSelectsAllPages
                          ? `Select all matching ${activeFilterLabel} results`
                          : 'Select all visible loaded results'
                      }
                    />
                  </th>
                  <th className="pb-col-name">Name</th>
                  <th className="pb-col-safety">Safety</th>
                  <th className="pb-num pb-col-size">Size</th>
                  <th className="pb-num pb-col-estimate">Cleanup est.</th>
                </tr>
              </thead>
              <tbody>
                {(isList ? list === null : tree === null) ? (
                  <tr>
                    <td colSpan={5} role="status" className="pb-table-empty">
                      {activeError === null
                        ? isList
                          ? 'Loading matching results…'
                          : 'Preparing the Explorer tree…'
                        : isList
                          ? 'Matching results are unavailable.'
                          : 'The Explorer tree is unavailable.'}
                    </td>
                  </tr>
                ) : (
                  <>
                    {tableRange.offsetTop > 0 && (
                      <tr aria-hidden="true" className="pb-virtual-spacer">
                        <td
                          colSpan={5}
                          style={{ height: tableRange.offsetTop }}
                        />
                      </tr>
                    )}
                    {Array.from(
                      { length: tableRange.end - tableRange.start },
                      (_, rowOffset) => {
                        const rowIndex =
                          effectiveTableWindowStart +
                          tableRange.start +
                          rowOffset
                        if (isList) {
                          const item = listRowAt(rowIndex)
                          if (item === undefined) {
                            return (
                              <tr
                                key={`placeholder-${rowIndex}`}
                                className="pb-virtual-placeholder"
                                aria-hidden="true"
                                aria-rowindex={rowIndex + 2}
                              >
                                <td colSpan={5} />
                              </tr>
                            )
                          }
                          return renderListRow(item, rowIndex)
                        }
                        const item = rowAt(rowIndex)
                        if (item === undefined) {
                          return (
                            <tr
                              key={`placeholder-${rowIndex}`}
                              className="pb-virtual-placeholder"
                              aria-hidden="true"
                              aria-rowindex={rowIndex + 2}
                            >
                              <td colSpan={5} />
                            </tr>
                          )
                        }
                        return renderTreeRow(item, rowIndex)
                      },
                    )}
                    {totalReportedItems === 0 && (
                      <tr>
                        <td colSpan={5} className="pb-table-empty">
                          {isList
                            ? 'No results match this filter.'
                            : 'No results match this filter. The scan root remains visible.'}
                        </td>
                      </tr>
                    )}
                    {tableRange.offsetBottom > 0 && (
                      <tr aria-hidden="true" className="pb-virtual-spacer">
                        <td
                          colSpan={5}
                          style={{ height: tableRange.offsetBottom }}
                        />
                      </tr>
                    )}
                  </>
                )}
              </tbody>
            </table>
          </div>

          <ExplorerItemDetails
            sectionRef={detailsRef}
            row={focusedDetailsRow}
            scanRootPath={scanRootPath}
            selectionBusy={props.reviewPending || props.selectionPending}
            onDeselectParent={props.onDeselectParent}
            onOpenReceipt={props.onOpenReceipt}
            onShowInTree={isList ? props.onShowInTree : undefined}
            onEscape={() => {
              if (focusedPath !== null) focusPath(focusedPath)
            }}
          />
        </section>

        <section
          className="pb-results-pane pb-results-pane--treemap"
          data-testid="results-treemap-pane"
          aria-label="Treemap view"
        >
          <TreeSizeTreemap
            view={props.treemap}
            detail={props.treemapDetail}
            pending={props.treemapPending}
            focusExplorer={props.focusReveal}
            onNavigate={props.onTreemapNavigate}
            onDetail={props.onTreemapDetail}
            selectionView={props.selectionView}
            onOpenReceipt={props.onOpenReceipt}
          />
        </section>
      </div>

      {props.receiptPending && (
        <div className="pb-receipt-status" role="status">
          <LoadingSpinner size="sm" />
          <span>Loading receipt…</span>
        </div>
      )}
      {props.receipt !== null && (
        <ReceiptDrawer
          item={props.receipt}
          onClose={props.onCloseReceipt}
          onCleanReviewItem={props.onCleanReviewItem}
          cleanupPending={props.cleanupPending}
          cleanupAuthorized={props.cleanupAuthorized}
        />
      )}

      <footer className="pb-cta-footer" data-testid="results-cta-footer">
        <div className="pb-status-copy" data-testid="results-statusbar">
          <span className="pb-selected-count pb-num">
            {props.selectionView.summary.selectedCount} selected ·{' '}
            {formatBytes(props.selectionView.summary.estimatedCleanupBytes)}{' '}
            estimated cleanup
          </span>
          <span className="pb-status-meta pb-num">
            {props.summary.total.toLocaleString()} classified items · on-device
          </span>
        </div>
        <button
          type="button"
          className="pb-btn pb-btn--primary"
          disabled={
            props.selectionView.summary.selectedCount === 0 ||
            props.selectionPending ||
            props.reviewPending ||
            !props.cleanupAuthorized
          }
          onClick={props.onOpenReview}
        >
          {props.reviewPending ? 'Preparing review…' : 'Review cleanup'}
        </button>
      </footer>
    </section>
  )
}
