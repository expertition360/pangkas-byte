import { Effect } from 'effect'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import {
  getScanCleanupReview,
  getScanCleanupReviewChunk,
  getScanCleanupReviewSelectionChunk,
  getScanResultInitial,
  getScanResultPage,
  getScanResultReceipt,
  getScanResultSelectionView,
  getScanResultTreeChildren,
  getScanResultTreeReveal,
  getScanResultTreeSelection,
  getScanResultTreeSelectionStatuses,
  getScanResultTreeWindow,
  getScanResultTreemap,
  NativeResultAdapterError,
  type NativeResultAdapterDependencies,
} from './native-result-adapter'

const mocks = vi.hoisted(() => ({ invoke: vi.fn() }))
const dependencies = {
  invoke: mocks.invoke,
} satisfies NativeResultAdapterDependencies

const scanId = 'native-scan-1'
const triageItem = {
  path: '/Users/demo/.npm/cache.bin',
  name: 'cache.bin',
  kind: 'file',
  deletionAuthorized: true,
  logicalBytes: 4_096,
  modifiedTime: null,
  receipt: {
    verdict: 'safe',
    score: 1,
    flags: { large: false, stale: false },
    signals: [],
    vetoes: [],
    ownerProcessNames: [],
  },
  categoryLabel: 'Caches',
  costLine: '4 KB recoverable',
  vetoes: [],
  ownerProcessNames: [],
}
const page = {
  rows: [
    {
      path: triageItem.path,
      name: triageItem.name,
      kind: 'file',
      deletionAuthorized: true,
      logicalBytes: triageItem.logicalBytes,
      estimatedCleanupBytes: 4_096,
      verdict: 'safe',
      large: false,
      stale: false,
      reason: 'safe',
    },
  ],
  pageIndex: 0,
  pageCount: 1,
  from: 1,
  to: 1,
  total: 1,
}
const treemap = {
  rootPath: '/Users/demo',
  rootName: 'demo',
  logicalBytes: triageItem.logicalBytes,
  detail: 'medium',
  cells: [],
  ancestors: [{ path: '/Users/demo', name: 'demo' }],
  hiddenItems: 0,
}
const treeRow = {
  path: triageItem.path,
  parentPath: '/Users/demo',
  name: triageItem.name,
  kind: 'file' as const,
  depth: 1,
  logicalBytes: triageItem.logicalBytes,
  allocatedBytes: triageItem.logicalBytes,
  allocatedKnown: true,
  modifiedTime: null,
  visible: true,
  deletionAuthorized: true,
  selectable: true,
  contextOnly: false,
  selectionState: 'unselected' as const,
  includedByPath: null,
  includedByName: null,
  estimatedCleanupBytes: triageItem.logicalBytes,
  verdict: 'safe' as const,
  large: false,
  stale: false,
  reason: 'safe',
  hasChildren: false,
  childrenComplete: true,
  omittedChildrenCount: 0,
  omittedChildrenBytes: 0,
  omissionReason: null,
  directoryComplete: true,
  estimated: false,
  unknownGaps: 0,
  notableFiles: 1,
  directories: 0,
  foldedFiles: 0,
  foldedBytes: 0,
  percentOfParent: 100,
  isSymlink: false,
  duplicateLink: false,
  countsTowardUnique: true,
}
const treeWindow = {
  root: {
    ...treeRow,
    path: '/Users/demo',
    parentPath: null,
    name: 'demo',
    kind: 'dir' as const,
    depth: 0,
    logicalBytes: triageItem.logicalBytes,
    allocatedBytes: triageItem.logicalBytes,
    selectionState: 'mixed' as const,
    selectable: false,
    contextOnly: true,
    hasChildren: true,
    notableFiles: 1,
  },
  rows: [treeRow],
  filter: 'all' as const,
  expandedPaths: [],
  pageIndex: 0,
  pageCount: 1,
  from: 1,
  to: 1,
  total: 1,
  reveal: null,
}
const initial = {
  scanId,
  summary: { total: 1, safe: 1, review: 0, large: 0, stale: 0 },
  page,
  treemap,
  gaps: [],
  gapTotal: 0,
  unknownGapTotal: 0,
  policySkips: 0,
  cancelled: false,
  incomplete: false,
}
const reviewItem = { ...triageItem, estimatedCleanupBytes: 4_096 }
const reviewBatch = {
  items: [reviewItem],
  offset: 0,
  nextOffset: null,
  total: 1,
  requestedPaths: 1,
  estimatedBytes: 4_096,
  hasReviewItems: false,
  permanentAllowed: true,
  categories: [
    {
      label: 'npm cache',
      isCategorized: true,
      verdict: 'safe' as const,
      count: 1,
      estimatedBytes: 4_096,
    },
  ],
}

describe('native result adapter', () => {
  beforeEach(() => mocks.invoke.mockReset())

  it('routes each result operation with the exact native command arguments', async () => {
    mocks.invoke
      .mockResolvedValueOnce(initial)
      .mockResolvedValueOnce(page)
      .mockResolvedValueOnce(triageItem)
      .mockResolvedValueOnce([reviewItem])
      .mockResolvedValueOnce(reviewBatch)
      .mockResolvedValueOnce(treemap)

    await Effect.runPromise(getScanResultInitial(scanId, dependencies))
    await Effect.runPromise(
      getScanResultPage(scanId, 'review', 2, dependencies),
    )
    await Effect.runPromise(
      getScanResultReceipt(scanId, triageItem.path, dependencies),
    )
    await Effect.runPromise(
      getScanCleanupReview(scanId, [triageItem.path], dependencies),
    )
    await Effect.runPromise(
      getScanCleanupReviewChunk(scanId, [triageItem.path], 0, dependencies),
    )
    await Effect.runPromise(
      getScanResultTreemap(scanId, '/Users/demo', 'high', dependencies),
    )

    expect(mocks.invoke.mock.calls).toEqual([
      ['get_scan_result_initial', { scanId }],
      ['get_scan_result_page', { scanId, filter: 'review', pageIndex: 2 }],
      ['get_scan_result_receipt', { scanId, path: triageItem.path }],
      ['get_scan_cleanup_review', { scanId, paths: [triageItem.path] }],
      [
        'get_scan_cleanup_review_chunk',
        { scanId, paths: [triageItem.path], offset: 0 },
      ],
      [
        'get_scan_result_treemap',
        { scanId, path: '/Users/demo', detail: 'high' },
      ],
    ])
  })

  it('routes bounded tree-window queries as one typed native request', async () => {
    const query = {
      filter: 'review' as const,
      expandedPaths: ['/Users/demo'],
      pageIndex: 2,
      selection: {
        matchingFilters: ['safe'] as const,
        includedPaths: [],
        excludedPaths: [],
      },
      revealPath: triageItem.path,
    }
    mocks.invoke.mockResolvedValue(treeWindow)

    const result = await Effect.runPromise(
      getScanResultTreeWindow(scanId, query, dependencies),
    )

    expect(result).toEqual(treeWindow)
    expect(mocks.invoke).toHaveBeenCalledWith('get_scan_result_tree_window', {
      scanId,
      query,
    })
  })

  it('rejects malformed native responses with a typed adapter error', async () => {
    mocks.invoke.mockResolvedValue({ rows: [] })

    await expect(
      Effect.runPromise(getScanResultPage(scanId, 'all', 0, dependencies)),
    ).rejects.toBeInstanceOf(NativeResultAdapterError)
  })

  it('preserves per-row deletion authorization from native results', async () => {
    mocks.invoke.mockResolvedValue({
      ...page,
      rows: [{ ...page.rows[0], deletionAuthorized: false }],
    })

    const result = await Effect.runPromise(
      getScanResultPage(scanId, 'all', 0, dependencies),
    )

    expect(result.rows[0]?.deletionAuthorized).toBe(false)
  })

  it('routes compact selection queries with bounded path and chunk arguments', async () => {
    const selection = {
      matchingFilters: ['safe'] as const,
      includedPaths: ['/Users/demo/.npm'],
      excludedPaths: [],
    }
    const selectionView = {
      summary: {
        selectedCount: 1,
        estimatedCleanupBytes: 4_096,
        folderCount: 1,
      },
      statuses: [
        {
          path: triageItem.path,
          state: 'included' as const,
          includedByPath: '/Users/demo/.npm',
          includedByName: '.npm',
        },
      ],
    }
    mocks.invoke
      .mockResolvedValueOnce(selectionView)
      .mockResolvedValueOnce({ ...reviewBatch, reviewToken: 'tok-review-0' })
      .mockResolvedValueOnce({ ...triageItem, reviewToken: 'tok-receipt-1' })

    await Effect.runPromise(
      getScanResultSelectionView(
        scanId,
        selection,
        [triageItem.path],
        dependencies,
      ),
    )
    const decodedBatch = await Effect.runPromise(
      getScanCleanupReviewSelectionChunk(scanId, selection, 0, dependencies),
    )
    const decodedReceipt = await Effect.runPromise(
      getScanResultReceipt(scanId, triageItem.path, dependencies),
    )
    expect(decodedBatch.reviewToken).toBe('tok-review-0')
    expect(decodedReceipt?.reviewToken).toBe('tok-receipt-1')

    expect(mocks.invoke.mock.calls).toEqual([
      [
        'get_scan_result_selection_view',
        { scanId, selection, paths: [triageItem.path] },
      ],
      [
        'get_scan_cleanup_review_selection_chunk',
        { scanId, selection, offset: 0 },
      ],
      ['get_scan_result_receipt', { scanId, path: triageItem.path }],
    ])
  })

  it('routes immutable child pages, reveals, and tree selection natively', async () => {
    const childRow = Object.fromEntries(
      Object.entries(treeRow).filter(
        ([key]) =>
          key !== 'selectionState' &&
          key !== 'includedByPath' &&
          key !== 'includedByName',
      ),
    )
    const childPage = {
      parentPath: '/Users/demo',
      parent: {
        ...childRow,
        path: '/Users/demo',
        parentPath: null,
        name: 'demo',
        kind: 'dir',
        depth: 0,
      },
      rows: [childRow],
      filter: 'all',
      pageIndex: 0,
      pageCount: 1,
      from: 1,
      to: 1,
      total: 1,
    }
    const reveal = {
      path: triageItem.path,
      ancestorPaths: ['/Users/demo'],
      relativeIndex: 0,
      visibleIndex: null,
    }
    const treeSelectionView = {
      summary: { selectedCount: 0, estimatedCleanupBytes: 0, folderCount: 0 },
      statuses: [
        {
          path: triageItem.path,
          state: 'unselected',
          includedByPath: null,
          includedByName: null,
        },
      ],
    }
    const emptySelection = {
      matchingFilters: [],
      includedPaths: [],
      excludedPaths: [],
    }
    mocks.invoke
      .mockResolvedValueOnce(childPage)
      .mockResolvedValueOnce(reveal)
      .mockResolvedValueOnce(treeSelectionView)

    await Effect.runPromise(
      getScanResultTreeChildren(
        scanId,
        { parentPath: '/Users/demo', filter: 'all', pageIndex: 0 },
        dependencies,
      ),
    )
    await Effect.runPromise(
      getScanResultTreeReveal(
        scanId,
        { path: triageItem.path, filter: 'all' },
        dependencies,
      ),
    )
    await Effect.runPromise(
      getScanResultTreeSelection(
        scanId,
        emptySelection,
        [triageItem.path],
        dependencies,
      ),
    )

    expect(mocks.invoke.mock.calls).toEqual([
      [
        'get_scan_result_tree_children',
        {
          scanId,
          query: { parentPath: '/Users/demo', filter: 'all', pageIndex: 0 },
        },
      ],
      [
        'get_scan_result_tree_reveal',
        { scanId, path: triageItem.path, filter: 'all' },
      ],
      [
        'get_scan_result_tree_selection',
        { scanId, selection: emptySelection, paths: [triageItem.path] },
      ],
    ])
  })

  it('routes status-only tree selection deltas natively', async () => {
    const statuses = [
      {
        path: '/Users/demo/.npm',
        state: 'mixed' as const,
        includedByPath: null,
        includedByName: null,
      },
      {
        path: triageItem.path,
        state: 'selected' as const,
        includedByPath: null,
        includedByName: null,
      },
    ]
    const selection = {
      matchingFilters: [] as const,
      includedPaths: [triageItem.path],
      excludedPaths: [],
    }
    mocks.invoke.mockResolvedValueOnce(statuses)

    const result = await Effect.runPromise(
      getScanResultTreeSelectionStatuses(
        scanId,
        selection,
        statuses.map((status) => status.path),
        dependencies,
      ),
    )

    expect(result).toEqual(statuses)
    expect(mocks.invoke.mock.calls).toEqual([
      [
        'get_scan_result_tree_selection_statuses',
        {
          scanId,
          selection,
          paths: ['/Users/demo/.npm', triageItem.path],
        },
      ],
    ])
  })

  it('maps malformed status-only responses to the adapter error', async () => {
    mocks.invoke.mockResolvedValueOnce([{ path: '/Users/demo', state: 'nope' }])

    await expect(
      Effect.runPromise(
        getScanResultTreeSelectionStatuses(
          scanId,
          { matchingFilters: [], includedPaths: [], excludedPaths: [] },
          ['/Users/demo'],
          dependencies,
        ),
      ),
    ).rejects.toBeInstanceOf(NativeResultAdapterError)
  })
})
