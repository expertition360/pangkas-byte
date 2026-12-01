import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import type { DirNode, ScanResult } from './scan-wire'
import { createResultSession, type ResultActivity } from './result-session'
import type { ResultReadySnapshot } from './result-model'
import type {
  ResultWorkerCommand,
  ResultWorkerResponse,
} from './result-worker-protocol'
import type { ScanSource } from './gateway'
import type { NativeResultAdapterDependencies } from './native-result-adapter'

const mocks = vi.hoisted(() => ({ invoke: vi.fn() }))
const dependencies = {
  invoke: mocks.invoke,
} satisfies NativeResultAdapterDependencies

interface FakeWorker {
  onmessage: ((event: MessageEvent<unknown>) => void) | null
  onerror: ((event: ErrorEvent) => void) | null
  onmessageerror: (() => void) | null
  postMessage: (message: ResultWorkerCommand) => void
  terminate: () => void
}

const systemInfo = {
  homePath: '/Users/demo',
  platform: 'darwin' as const,
  nowEpochSecs: 1_700_000_000,
}
const page = {
  rows: [],
  pageIndex: 0,
  pageCount: 1,
  from: 0,
  to: 0,
  total: 0,
}
const treemap = {
  rootPath: '/Users/demo',
  rootName: 'demo',
  logicalBytes: 0,
  detail: 'medium' as const,
  cells: [],
  ancestors: [{ path: '/Users/demo', name: 'demo' }],
  hiddenItems: 0,
}
const initial: ResultReadySnapshot = {
  scanId: 'native-scan-1',
  summary: { total: 0, safe: 0, review: 0, large: 0, stale: 0 },
  page,
  treemap,
  gaps: [],
  gapTotal: 0,
  unknownGapTotal: 0,
  policySkips: 0,
  cancelled: false,
  incomplete: false,
}
const reviewBatch = {
  items: [],
  offset: 0,
  nextOffset: null,
  total: 0,
  requestedPaths: 0,
  estimatedBytes: 0,
  hasReviewItems: false,
  permanentAllowed: false,
  categories: [],
}
const selectionView = {
  summary: { selectedCount: 0, estimatedCleanupBytes: 0, folderCount: 0 },
  statuses: [],
}
const treeChildRow = {
  path: '/Users/demo/item.bin',
  parentPath: '/Users/demo',
  name: 'item.bin',
  kind: 'file' as const,
  depth: 1,
  logicalBytes: 10,
  allocatedBytes: 10,
  allocatedKnown: true,
  modifiedTime: null,
  visible: true,
  deletionAuthorized: true,
  selectable: true,
  contextOnly: false,
  estimatedCleanupBytes: 10,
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
const treeChildPage = {
  parentPath: '/Users/demo',
  parent: {
    ...treeChildRow,
    path: '/Users/demo',
    parentPath: null,
    name: 'demo',
    kind: 'dir' as const,
    depth: 0,
    selectable: false,
  },
  rows: [],
  filter: 'all' as const,
  pageIndex: 0,
  pageCount: 1,
  from: 0,
  to: 0,
  total: 0,
}
const treeSelectionView = {
  summary: { selectedCount: 0, estimatedCleanupBytes: 0, folderCount: 0 },
  statuses: [],
}
const treeSelectionStatuses = [
  {
    path: '/Users/demo',
    state: 'unselected' as const,
    includedByPath: null,
    includedByName: null,
  },
]

function nativeSource(): Extract<ScanSource, { kind: 'native' }> {
  return {
    kind: 'native',
    handle: { scanId: 'native-scan-1', cancelled: false },
    systemInfo,
  }
}

function decodedSource(): Extract<ScanSource, { kind: 'decoded' }> {
  const root: DirNode = {
    path: '/Users/demo',
    logicalBytes: 0,
    allocatedBytes: 0,
    allocatedKnown: true,
    notableFiles: 0,
    directories: 0,
    foldedFiles: 0,
    foldedBytes: 0,
    ageBands: [
      { files: 0, bytes: 0 },
      { files: 0, bytes: 0 },
    ],
    unknownGaps: 0,
    estimated: false,
    children: [],
  }
  const result: ScanResult = {
    root,
    cancelled: false,
    entriesSeen: 0,
    policySkips: 0,
    durationMs: 1,
    gaps: [],
    gapOverflow: 0,
    scanId: 'decoded-scan-1',
  }
  return { kind: 'decoded', result, systemInfo }
}

describe('native result session', () => {
  beforeEach(() => mocks.invoke.mockReset())
  afterEach(() => vi.unstubAllGlobals())

  it('does not construct a worker and routes every bounded operation natively', async () => {
    const workerConstructor = vi.fn(() => {
      throw new Error('native results must not construct a worker')
    })
    vi.stubGlobal('Worker', workerConstructor)
    mocks.invoke
      .mockResolvedValueOnce(initial)
      .mockResolvedValueOnce(page)
      .mockResolvedValueOnce(null)
      .mockResolvedValueOnce([])
      .mockResolvedValueOnce(reviewBatch)
      .mockResolvedValueOnce(selectionView)
      .mockResolvedValueOnce(reviewBatch)
      .mockResolvedValueOnce(treemap)
    const activities: ResultActivity[] = []

    const created = await createResultSession(
      nativeSource(),
      { staleDays: 90, largeMb: 100 },
      (activity) => activities.push(activity),
      undefined,
      dependencies,
    )
    await created.session.page('review', 2)
    await created.session.receipt('/Users/demo/item')
    await created.session.review(['/Users/demo/item'])
    await created.session.reviewChunk(['/Users/demo/item'], 0)
    await created.session.selectionView(
      { matchingFilters: [], includedPaths: [], excludedPaths: [] },
      ['/Users/demo/item'],
    )
    await created.session.reviewSelectionChunk(
      { matchingFilters: [], includedPaths: [], excludedPaths: [] },
      0,
    )
    await created.session.treemap('/Users/demo', 'high')

    expect(workerConstructor).not.toHaveBeenCalled()
    expect(activities).toEqual([{ phase: 'preparing' }])
    expect(mocks.invoke.mock.calls).toEqual([
      ['get_scan_result_initial', { scanId: 'native-scan-1' }],
      [
        'get_scan_result_page',
        { scanId: 'native-scan-1', filter: 'review', pageIndex: 2 },
      ],
      [
        'get_scan_result_receipt',
        { scanId: 'native-scan-1', path: '/Users/demo/item' },
      ],
      [
        'get_scan_cleanup_review',
        { scanId: 'native-scan-1', paths: ['/Users/demo/item'] },
      ],
      [
        'get_scan_cleanup_review_chunk',
        { scanId: 'native-scan-1', paths: ['/Users/demo/item'], offset: 0 },
      ],
      [
        'get_scan_result_selection_view',
        {
          scanId: 'native-scan-1',
          selection: {
            matchingFilters: [],
            includedPaths: [],
            excludedPaths: [],
          },
          paths: ['/Users/demo/item'],
        },
      ],
      [
        'get_scan_cleanup_review_selection_chunk',
        {
          scanId: 'native-scan-1',
          selection: {
            matchingFilters: [],
            includedPaths: [],
            excludedPaths: [],
          },
          offset: 0,
        },
      ],
      [
        'get_scan_result_treemap',
        { scanId: 'native-scan-1', path: '/Users/demo', detail: 'high' },
      ],
    ])

    created.session.dispose()
    await expect(created.session.page('all', 0)).rejects.toThrow(
      'Result session was closed.',
    )
    expect(mocks.invoke).toHaveBeenCalledTimes(8)
  })

  it('routes tree windows through the immutable child-page cache', async () => {
    mocks.invoke
      .mockResolvedValueOnce(initial)
      .mockResolvedValueOnce(treeChildPage)
      .mockResolvedValueOnce(treeSelectionStatuses)

    const created = await createResultSession(
      nativeSource(),
      { staleDays: 90, largeMb: 100 },
      () => {},
      undefined,
      dependencies,
    )
    const query = {
      filter: 'all' as const,
      expandedPaths: ['/Users/demo'],
      pageIndex: 0,
      selection: { matchingFilters: [], includedPaths: [], excludedPaths: [] },
    }

    const window = await created.session.treeWindow(query)
    expect(window.root.path).toBe('/Users/demo')
    expect(window.rows).toEqual([])
    expect(window.expandedPaths).toEqual([])
    expect(window.root.selectionState).toBe('unselected')
    expect(mocks.invoke.mock.calls).toEqual([
      ['get_scan_result_initial', { scanId: 'native-scan-1' }],
      [
        'get_scan_result_tree_children',
        {
          scanId: 'native-scan-1',
          query: { parentPath: '/Users/demo', filter: 'all', pageIndex: 0 },
        },
      ],
      [
        'get_scan_result_tree_selection_statuses',
        {
          scanId: 'native-scan-1',
          selection: {
            matchingFilters: [],
            includedPaths: [],
            excludedPaths: [],
          },
          paths: ['/Users/demo'],
        },
      ],
    ])

    const peeked = created.treeCache.peekTreeWindow(query)
    expect(peeked).toEqual(window)
    expect(mocks.invoke).toHaveBeenCalledTimes(3)

    created.session.dispose()
    expect(created.treeCache.stats().disposed).toBe(true)
  })

  it('stops accepting calls after its AbortSignal is aborted', async () => {
    const controller = new AbortController()
    mocks.invoke.mockResolvedValueOnce(initial)

    const created = await createResultSession(
      nativeSource(),
      { staleDays: 90, largeMb: 100 },
      () => {},
      controller.signal,
      dependencies,
    )
    controller.abort()

    await expect(created.session.receipt('/Users/demo/item')).rejects.toThrow(
      'Result session was closed.',
    )
    expect(mocks.invoke).toHaveBeenCalledTimes(1)
  })
})
describe('decoded result session', () => {
  beforeEach(() => mocks.invoke.mockReset())
  afterEach(() => vi.unstubAllGlobals())

  it('keeps the persistent worker path for decoded sources', async () => {
    let worker: FakeWorker
    const sentOperations: string[] = []
    const emit = (message: ResultWorkerResponse): void => {
      worker.onmessage?.(
        new MessageEvent<unknown>('message', { data: message }),
      )
    }
    worker = {
      onmessage: null,
      onerror: null,
      onmessageerror: null,
      postMessage: (message) => {
        if (message.type === 'initialize') {
          emit({ type: 'ready', value: initial })
          return
        }
        sentOperations.push(message.operation)
        switch (message.operation) {
          case 'page':
            emit({
              type: 'response',
              requestId: message.requestId,
              operation: 'page',
              value: page,
            })
            break
          case 'receipt':
            emit({
              type: 'response',
              requestId: message.requestId,
              operation: 'receipt',
              value: null,
            })
            break
          case 'review':
            emit({
              type: 'response',
              requestId: message.requestId,
              operation: 'review',
              value: [],
            })
            break
          case 'reviewChunk':
            emit({
              type: 'response',
              requestId: message.requestId,
              operation: 'reviewChunk',
              value: reviewBatch,
            })
            break
          case 'selectionView':
            emit({
              type: 'response',
              requestId: message.requestId,
              operation: 'selectionView',
              value: selectionView,
            })
            break
          case 'reviewSelectionChunk':
            emit({
              type: 'response',
              requestId: message.requestId,
              operation: 'reviewSelectionChunk',
              value: reviewBatch,
            })
            break
          case 'treemap':
            emit({
              type: 'response',
              requestId: message.requestId,
              operation: 'treemap',
              value: treemap,
            })
            break
          case 'treeChildren':
            emit({
              type: 'response',
              requestId: message.requestId,
              operation: 'treeChildren',
              value: treeChildPage,
            })
            break
          case 'treeSelection':
            emit({
              type: 'response',
              requestId: message.requestId,
              operation: 'treeSelection',
              value: treeSelectionView,
            })
            break
          case 'treeSelectionStatuses':
            emit({
              type: 'response',
              requestId: message.requestId,
              operation: 'treeSelectionStatuses',
              value: treeSelectionStatuses,
            })
            break
        }
      },
      terminate: () => {},
    }
    const workerConstructor = vi.fn(function WorkerMock() {
      return worker
    })
    vi.stubGlobal('Worker', workerConstructor)

    const created = await createResultSession(
      decodedSource(),
      { staleDays: 90, largeMb: 100 },
      () => {},
    )
    await expect(created.session.page('all', 0)).resolves.toEqual(page)
    await expect(
      created.session.selectionView(
        { matchingFilters: [], includedPaths: [], excludedPaths: [] },
        [],
      ),
    ).resolves.toEqual(selectionView)
    await expect(
      created.session.reviewSelectionChunk(
        { matchingFilters: [], includedPaths: [], excludedPaths: [] },
        0,
      ),
    ).resolves.toEqual(reviewBatch)
    const window = await created.session.treeWindow({
      filter: 'all',
      expandedPaths: [],
      pageIndex: 0,
      selection: { matchingFilters: [], includedPaths: [], excludedPaths: [] },
    })
    expect(window.root.path).toBe('/Users/demo')
    expect(window.rows).toEqual([])
    expect(sentOperations).toContain('treeSelectionStatuses')
    expect(sentOperations).not.toContain('treeSelection')
    expect(workerConstructor).toHaveBeenCalledOnce()
    created.session.dispose()
  })
})
