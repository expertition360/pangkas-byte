import { describe, expect, it } from 'vitest'
import type { DirNode, ScanResult, TreeNode } from './scan-wire'
import type {
  ResultFilter,
  ResultSelection,
  ResultTreeChildrenQuery,
  ResultTreeQuery,
  ResultTreeRevealQuery,
} from './result-model'
import {
  emptyResultSelection,
  includeResultPath,
  PreparedResultModel,
} from './result-model'
import { createResultTreeCacheSession } from './result-tree-cache'
import type {
  ResultTreeCacheSession,
  ResultTreeCacheSource,
} from './result-tree-cache'
import { RESULTS_PAGE_SIZE } from './results-window'

const NOW_EPOCH_SECS = 1_700_000_000
const DAY_SECS = 86_400
const LIVE_TIME = NOW_EPOCH_SECS - 1_000
const STALE_TIME = NOW_EPOCH_SECS - 300 * DAY_SECS

const systemInfo = {
  homePath: '/Users/demo',
  platform: 'darwin' as const,
  nowEpochSecs: NOW_EPOCH_SECS,
}

function fileNode(
  path: string,
  logicalBytes: number,
  modifiedTime = LIVE_TIME,
  countsTowardUnique = true,
): TreeNode {
  return {
    kind: 'file',
    file: {
      path,
      logicalBytes,
      allocatedBytes: logicalBytes,
      modifiedTime,
      isSymlink: false,
      duplicateLink: !countsTowardUnique,
      countsTowardUnique,
    },
  }
}

function directory(path: string, children: TreeNode[]): DirNode {
  return {
    path,
    logicalBytes: children.reduce(
      (total, child) =>
        total +
        (child.kind === 'dir'
          ? child.dir.logicalBytes
          : child.file.countsTowardUnique
            ? child.file.logicalBytes
            : 0),
      0,
    ),
    allocatedBytes: 0,
    allocatedKnown: true,
    notableFiles: children.reduce(
      (total, child) =>
        total + (child.kind === 'dir' ? child.dir.notableFiles : 1),
      0,
    ),
    directories: children.reduce(
      (total, child) =>
        total + (child.kind === 'dir' ? child.dir.directories + 1 : 0),
      0,
    ),
    foldedFiles: 0,
    foldedBytes: 0,
    ageBands: [
      { files: 0, bytes: 0 },
      { files: 0, bytes: 0 },
    ],
    unknownGaps: 0,
    estimated: false,
    children,
  }
}

function scanWithRoot(root: DirNode): ScanResult {
  return {
    root,
    cancelled: false,
    entriesSeen: root.directories + root.notableFiles,
    policySkips: 0,
    durationMs: 1,
    gaps: [],
    gapOverflow: 0,
    scanId: 'scan-test',
  }
}

function makeModel(root: DirNode): PreparedResultModel {
  return new PreparedResultModel(scanWithRoot(root), systemInfo, {
    staleDays: 90,
    largeMb: 100,
  })
}

type RecordedCall =
  | { method: 'childrenPage'; query: ResultTreeChildrenQuery }
  | { method: 'reveal'; query: ResultTreeRevealQuery }
  | {
      method: 'selection'
      selection: ResultSelection
      paths: string[]
    }
  | {
      method: 'selectionStatuses'
      selection: ResultSelection
      paths: string[]
    }

interface InstrumentedSource {
  source: ResultTreeCacheSource
  calls: RecordedCall[]
}

function instrument(model: PreparedResultModel): InstrumentedSource {
  const calls: RecordedCall[] = []
  const source: ResultTreeCacheSource = {
    rootPath: '/volume',
    async childrenPage(query) {
      calls.push({ method: 'childrenPage', query })
      return structuredClone(model.treeChildren(query))
    },
    async reveal(query) {
      calls.push({ method: 'reveal', query })
      return structuredClone(model.treeReveal(query))
    },
    async selection(selection, paths) {
      calls.push({ method: 'selection', selection, paths: [...paths] })
      return structuredClone(model.treeSelection(selection, paths))
    },
  }
  return { source, calls }
}

/** Production-like source with the status-only selection read. */
function instrumentWithStatuses(
  model: PreparedResultModel,
): InstrumentedSource {
  const calls: RecordedCall[] = []
  const source: ResultTreeCacheSource = {
    rootPath: '/volume',
    async childrenPage(query) {
      calls.push({ method: 'childrenPage', query })
      return structuredClone(model.treeChildren(query))
    },
    async reveal(query) {
      calls.push({ method: 'reveal', query })
      return structuredClone(model.treeReveal(query))
    },
    async selection(selection, paths) {
      calls.push({ method: 'selection', selection, paths: [...paths] })
      return structuredClone(model.treeSelection(selection, paths))
    },
    async selectionStatuses(selection, paths) {
      calls.push({ method: 'selectionStatuses', selection, paths: [...paths] })
      return structuredClone(model.treeSelectionStatuses(selection, paths))
    },
  }
  return { source, calls }
}

function treeQuery(
  expandedPaths: ReadonlyArray<string>,
  pageIndex: number,
  selection: ResultSelection,
  filter: ResultFilter = 'all',
  revealPath: string | null = null,
): ResultTreeQuery {
  return { filter, expandedPaths, pageIndex, selection, revealPath }
}

async function expectWindowParity(
  session: ResultTreeCacheSession,
  model: PreparedResultModel,
  query: ResultTreeQuery,
): Promise<void> {
  const actual = await session.treeWindow(query)
  expect(actual).toEqual(model.treeWindow(query))
}

function folderChildrenPageCalls(
  calls: RecordedCall[],
  parentPath: string,
): ResultTreeChildrenQuery[] {
  const queries: ResultTreeChildrenQuery[] = []
  for (const call of calls) {
    if (
      call.method === 'childrenPage' &&
      call.query.parentPath === parentPath
    ) {
      queries.push(call.query)
    }
  }
  return queries
}

/**
 * A small nested fixture:
 *   /volume/root.bin
 *   /volume/folder/large.bin
 *   /volume/folder/small.bin
 *   /volume/tiny.bin
 */
function smallNestedModel(): PreparedResultModel {
  const folder = directory('/volume/folder', [
    fileNode('/volume/folder/large.bin', 200),
    fileNode('/volume/folder/small.bin', 20),
  ])
  return makeModel(
    directory('/volume', [
      fileNode('/volume/root.bin', 300),
      { kind: 'dir', dir: folder },
      fileNode('/volume/tiny.bin', 1),
    ]),
  )
}

describe('createResultTreeCacheSession', () => {
  it('answers a warm window with zero new requests and full model parity', async () => {
    const model = smallNestedModel()
    const { source, calls } = instrument(model)
    const session = createResultTreeCacheSession(source)
    const query = treeQuery(['/volume/folder'], 0, emptyResultSelection())

    const cold = await session.treeWindow(query)
    expect(cold).toEqual(model.treeWindow(query))
    const coldCalls = calls.length
    expect(coldCalls).toBeGreaterThan(0)

    const warm = await session.treeWindow(query)
    expect(warm).toEqual(model.treeWindow(query))
    expect(calls.length).toBe(coldCalls)
  })

  it('does not refetch children when a folder collapses and reopens', async () => {
    const model = smallNestedModel()
    const { source, calls } = instrument(model)
    const session = createResultTreeCacheSession(source)
    const collapsed = treeQuery([], 0, emptyResultSelection())
    const expanded = treeQuery(['/volume/folder'], 0, emptyResultSelection())

    await expectWindowParity(session, model, expanded)
    const before = folderChildrenPageCalls(calls, '/volume/folder').length
    expect(before).toBe(1)

    await expectWindowParity(session, model, collapsed)
    await expectWindowParity(session, model, expanded)

    const after = folderChildrenPageCalls(calls, '/volume/folder').length
    expect(after).toBe(before)
  })

  it('reuses child pages across a selection change and refreshes statuses', async () => {
    const model = smallNestedModel()
    const { source, calls } = instrument(model)
    const session = createResultTreeCacheSession(source)
    const firstSelection = emptyResultSelection()
    const secondSelection = includeResultPath(
      emptyResultSelection(),
      '/volume/folder',
    )
    const firstQuery = treeQuery(['/volume/folder'], 0, firstSelection)
    const secondQuery = treeQuery(['/volume/folder'], 0, secondSelection)

    await expectWindowParity(session, model, firstQuery)
    const pageCalls = calls.filter(
      (call) => call.method === 'childrenPage',
    ).length
    const selectionCalls = calls.filter(
      (call) => call.method === 'selection',
    ).length

    await expectWindowParity(session, model, secondQuery)
    expect(calls.filter((call) => call.method === 'childrenPage').length).toBe(
      pageCalls,
    )
    expect(
      calls.filter((call) => call.method === 'selection').length,
    ).toBeGreaterThan(selectionCalls)
  })

  it('reuses pages per filter identity and never refetches a known filter', async () => {
    const folder = directory('/volume/folder', [
      fileNode('/volume/folder/stale.bin', 300, STALE_TIME),
      fileNode('/volume/folder/live.bin', 100),
    ])
    const model = makeModel(
      directory('/volume', [
        fileNode('/volume/root.bin', 300),
        { kind: 'dir', dir: folder },
      ]),
    )
    const { source, calls } = instrument(model)
    const session = createResultTreeCacheSession(source)
    const selection = emptyResultSelection()
    const allQuery = treeQuery(['/volume/folder'], 0, selection, 'all')
    const staleQuery = treeQuery(['/volume/folder'], 0, selection, 'stale')

    await expectWindowParity(session, model, allQuery)
    await expectWindowParity(session, model, staleQuery)

    const before = calls.filter(
      (call) => call.method === 'childrenPage' && call.query.filter === 'all',
    ).length
    expect(before).toBeGreaterThan(0)
    const callsBefore = calls.length

    await expectWindowParity(session, model, allQuery)

    const after = calls.filter(
      (call) => call.method === 'childrenPage' && call.query.filter === 'all',
    ).length
    expect(after).toBe(before)
    expect(calls.length).toBe(callsBefore)
  })

  it('fetches only the window pages a wide expanded folder needs', async () => {
    const files = Array.from({ length: 150 }, (_, index) =>
      fileNode(`/volume/wide/file-${index}.bin`, 10_000 - index),
    )
    const model = makeModel(
      directory('/volume', [
        { kind: 'dir', dir: directory('/volume/wide', files) },
      ]),
    )
    const { source, calls } = instrument(model)
    const session = createResultTreeCacheSession(source)
    const selection = emptyResultSelection()
    const pageOne = treeQuery(['/volume/wide'], 1, selection)
    const pageZero = treeQuery(['/volume/wide'], 0, selection)

    // Soft assertions so one failing receipt does not hide the others.
    const first = await session.treeWindow(pageOne)
    const widePages = folderChildrenPageCalls(calls, '/volume/wide')
    expect.soft(widePages.some((query) => query.pageIndex === 1)).toBe(true)
    // The cache reads `page.total` (the folder child count) from the folder's
    // page 0, so that metadata fetch is expected alongside root page 0.
    expect.soft(widePages.some((query) => query.pageIndex === 0)).toBe(true)
    expect
      .soft(
        calls.some(
          (call) =>
            call.method === 'childrenPage' &&
            call.query.parentPath === '/volume' &&
            call.query.pageIndex === 0,
        ),
      )
      .toBe(true)
    expect.soft(first).toEqual(model.treeWindow(pageOne))

    const beforeZero = calls.length
    const zero = await session.treeWindow(pageZero)
    expect.soft(zero).toEqual(model.treeWindow(pageZero))
    expect.soft(calls.length).toBe(beforeZero + 1)

    const beforeRepeat = calls.length
    const repeat = await session.treeWindow(pageOne)
    expect.soft(repeat).toEqual(model.treeWindow(pageOne))
    expect.soft(calls.length).toBe(beforeRepeat)
  })

  it('computes a nested reveal visible index from cached pages', async () => {
    const sub = directory('/volume/folder/sub', [
      fileNode('/volume/folder/sub/target.bin', 50),
      fileNode('/volume/folder/sub/other.bin', 25),
    ])
    const folder = directory('/volume/folder', [
      fileNode('/volume/folder/big.bin', 200),
      { kind: 'dir', dir: sub },
    ])
    const model = makeModel(
      directory('/volume', [
        fileNode('/volume/root.bin', 300),
        { kind: 'dir', dir: folder },
      ]),
    )
    const { source } = instrument(model)
    const session = createResultTreeCacheSession(source)
    const query = treeQuery(
      ['/volume/folder', '/volume/folder/sub'],
      0,
      emptyResultSelection(),
      'all',
      '/volume/folder/sub/target.bin',
    )

    const actual = await session.treeWindow(query)
    const expected = model.treeWindow(query)
    expect(actual.reveal).toEqual(expected.reveal)
    expect(actual).toEqual(expected)
  })

  it('answers a warm peek synchronously and a cold peek with null', async () => {
    const model = smallNestedModel()
    const { source, calls } = instrument(model)
    const session = createResultTreeCacheSession(source)
    const query = treeQuery(['/volume/folder'], 0, emptyResultSelection())

    await expectWindowParity(session, model, query)
    const warmCalls = calls.length
    const peeked = session.peekTreeWindow(query)
    expect(peeked).toEqual(model.treeWindow(query))
    expect(calls.length).toBe(warmCalls)

    const fresh = createResultTreeCacheSession(source)
    expect(fresh.peekTreeWindow(query)).toBeNull()
  })

  it('keeps resident rows bounded and evicts under pressure', async () => {
    const folders: TreeNode[] = Array.from(
      { length: 4 },
      (_, folderIndex) =>
        ({
          kind: 'dir',
          dir: directory(
            `/volume/d${folderIndex}`,
            Array.from({ length: 100 }, (_, fileIndex) =>
              fileNode(
                `/volume/d${folderIndex}/file-${fileIndex}.bin`,
                1_000 - fileIndex,
              ),
            ),
          ),
        }) satisfies TreeNode,
    )
    const model = makeModel(directory('/volume', folders))
    const { source } = instrument(model)
    const session = createResultTreeCacheSession(source, { maxRows: 250 })

    for (let folderIndex = 0; folderIndex < 4; folderIndex += 1) {
      await expectWindowParity(
        session,
        model,
        treeQuery([`/volume/d${folderIndex}`], 0, emptyResultSelection()),
      )
    }

    const stats = session.stats()
    expect(stats.evictions).toBeGreaterThan(0)
    expect(stats.residentRows).toBeLessThanOrEqual(250 + RESULTS_PAGE_SIZE)
  })

  it('ignores late responses after dispose', async () => {
    const model = smallNestedModel()
    const rootPageQuery: ResultTreeChildrenQuery = {
      parentPath: '/volume',
      filter: 'all',
      pageIndex: 0,
    }
    let resolvePage: (
      page: ReturnType<PreparedResultModel['treeChildren']>,
    ) => void = () => {}
    const gate = new Promise<ReturnType<PreparedResultModel['treeChildren']>>(
      (resolve) => {
        resolvePage = resolve
      },
    )
    const source: ResultTreeCacheSource = {
      rootPath: '/volume',
      childrenPage: () => gate,
      async reveal(query) {
        return model.treeReveal(query)
      },
      async selection(selection, paths) {
        return model.treeSelection(selection, paths)
      },
    }
    const session = createResultTreeCacheSession(source)
    const query = treeQuery([], 0, emptyResultSelection())

    const pending = session.treeWindow(query).then(
      () => 'resolved',
      (error: Error) => error.message,
    )
    session.dispose()
    resolvePage(model.treeChildren(rootPageQuery))

    expect(await pending).toMatch(/disposed/)
    await expect(session.treeWindow(query)).rejects.toThrow(/disposed/)
    expect(session.stats().residentRows).toBe(0)
    expect(session.stats().disposed).toBe(true)
  })

  it('yields to a foreground window without stalling background prefetch', async () => {
    const folders: TreeNode[] = Array.from(
      { length: 3 },
      (_, folderIndex) =>
        ({
          kind: 'dir',
          dir: directory(`/volume/p${folderIndex}`, [
            fileNode(`/volume/p${folderIndex}/a.bin`, 30),
            fileNode(`/volume/p${folderIndex}/b.bin`, 20),
          ]),
        }) satisfies TreeNode,
    )
    const model = makeModel(directory('/volume', folders))
    const { source } = instrument(model)
    const session = createResultTreeCacheSession(source, {
      prefetchConcurrency: 1,
      foregroundConcurrency: 1,
    })
    const selection = emptyResultSelection()
    const query = treeQuery(['/volume/p0'], 0, selection)

    for (let folderIndex = 0; folderIndex < 3; folderIndex += 1) {
      session.prefetchTreeWindow(
        treeQuery([`/volume/p${folderIndex}`], 0, selection),
      )
    }

    const startedBeforeForeground = session.stats().prefetchStarted
    expect(startedBeforeForeground).toBeLessThanOrEqual(1)

    const foreground = await session.treeWindow(query)
    expect(foreground).toEqual(model.treeWindow(query))
  })

  it('recovers when a background prefetch fails', async () => {
    const model = smallNestedModel()
    const calls: RecordedCall[] = []
    let failNext = true
    const source: ResultTreeCacheSource = {
      rootPath: '/volume',
      async childrenPage(query) {
        calls.push({ method: 'childrenPage', query })
        if (failNext) {
          failNext = false
          throw new Error('prefetch unavailable')
        }
        return structuredClone(model.treeChildren(query))
      },
      async reveal(query) {
        calls.push({ method: 'reveal', query })
        return structuredClone(model.treeReveal(query))
      },
      async selection(selection, paths) {
        calls.push({ method: 'selection', selection, paths: [...paths] })
        return structuredClone(model.treeSelection(selection, paths))
      },
    }
    const session = createResultTreeCacheSession(source)

    session.prefetchChildren([
      { parentPath: '/volume', filter: 'all', pageIndex: 0 },
    ])
    await new Promise((resolve) => setTimeout(resolve, 0))

    const query = treeQuery(['/volume/folder'], 0, emptyResultSelection())
    await expectWindowParity(session, model, query)
  })

  it('records the exact bounded receipts for one cold window', async () => {
    const folder = directory('/volume/folder', [
      fileNode('/volume/folder/a.bin', 20),
      fileNode('/volume/folder/b.bin', 10),
    ])
    const model = makeModel(
      directory('/volume', [{ kind: 'dir', dir: folder }]),
    )
    const { source, calls } = instrument(model)
    const session = createResultTreeCacheSession(source)
    const query = treeQuery(['/volume/folder'], 0, emptyResultSelection())

    const window = await session.treeWindow(query)
    expect(window).toEqual(model.treeWindow(query))
    expect(calls).toEqual([
      {
        method: 'reveal',
        query: { path: '/volume/folder', filter: 'all' },
      },
      {
        method: 'childrenPage',
        query: { parentPath: '/volume', filter: 'all', pageIndex: 0 },
      },
      {
        method: 'childrenPage',
        query: { parentPath: '/volume/folder', filter: 'all', pageIndex: 0 },
      },
      {
        method: 'selection',
        selection: emptyResultSelection(),
        paths: [
          '/volume/folder',
          '/volume/folder/a.bin',
          '/volume/folder/b.bin',
          '/volume',
        ],
      },
    ])
  })

  it('holds queued prefetch until every foreground compose round finishes', async () => {
    const folders: TreeNode[] = Array.from({ length: 4 }, (_, index) => ({
      kind: 'dir',
      dir: directory(`/volume/p${index}`, [
        fileNode(`/volume/p${index}/a.bin`, 30 - index),
      ]),
    }))
    const model = makeModel(directory('/volume', folders))
    const events: string[] = []
    let queuePrefetch: () => void = () => {}
    let queueLateRead: () => void = () => {}
    let resolveBackground: (() => void) | null = null
    const backgroundDone = new Promise<void>((resolve) => {
      resolveBackground = resolve
    })
    const source: ResultTreeCacheSource = {
      rootPath: '/volume',
      async childrenPage(query) {
        events.push(`start:children:${query.parentPath}:${query.pageIndex}`)
        if (query.parentPath === '/volume/p1') {
          events.push(`end:children:${query.parentPath}:${query.pageIndex}`)
          resolveBackground?.()
          return structuredClone(model.treeChildren(query))
        }
        events.push(`end:children:${query.parentPath}:${query.pageIndex}`)
        return structuredClone(model.treeChildren(query))
      },
      async reveal(query) {
        events.push(`start:reveal:${query.path}`)
        // Queue background prefetch and a late foreground read from inside
        // the first foreground round.
        queuePrefetch()
        queueLateRead()
        events.push(`end:reveal:${query.path}`)
        return structuredClone(model.treeReveal(query))
      },
      async selection(selection, paths) {
        events.push(`start:selection:${paths.length}`)
        events.push(`end:selection:${paths.length}`)
        return structuredClone(model.treeSelection(selection, paths))
      },
    }
    let session: ResultTreeCacheSession
    session = createResultTreeCacheSession(source, {
      foregroundConcurrency: 1,
      prefetchConcurrency: 2,
    })
    queuePrefetch = () => {
      session.prefetchChildren([
        { parentPath: '/volume/p1', filter: 'all', pageIndex: 0 },
      ])
    }
    queueLateRead = () => {
      void session.childrenPage({
        parentPath: '/volume/p2',
        filter: 'all',
        pageIndex: 0,
      })
    }

    await session.treeWindow(
      treeQuery(['/volume/p0'], 0, emptyResultSelection()),
    )
    await backgroundDone

    const backgroundStart = events.indexOf('start:children:/volume/p1:0')
    const lateReadStart = events.indexOf('start:children:/volume/p2:0')
    const lastForegroundEnd = events.reduce(
      (last, event, index) =>
        event.startsWith('end:selection') ? index : last,
      -1,
    )
    expect(backgroundStart).toBeGreaterThan(-1)
    expect(lateReadStart).toBeGreaterThan(-1)
    // The late foreground intent wins the queued background job.
    expect(lateReadStart).toBeLessThan(backgroundStart)
    // Queued prefetch never starts between foreground compose rounds.
    expect(backgroundStart).toBeGreaterThan(lastForegroundEnd)
    expect(events.indexOf('start:children:/volume/p1:0')).toBe(
      events.lastIndexOf('start:children:/volume/p1:0'),
    )
    session.dispose()
  })

  it('reads one summary per positive identity and only status deltas after', async () => {
    const folder = directory('/volume/folder', [
      {
        kind: 'dir',
        dir: directory('/volume/folder/sub', [
          fileNode('/volume/folder/sub/deep.bin', 5),
        ]),
      },
      fileNode('/volume/folder/large.bin', 200),
      fileNode('/volume/folder/small.bin', 20),
    ])
    const model = makeModel(
      directory('/volume', [
        fileNode('/volume/root.bin', 300),
        { kind: 'dir', dir: folder },
        fileNode('/volume/tiny.bin', 1),
      ]),
    )
    const { source, calls } = instrumentWithStatuses(model)
    const session = createResultTreeCacheSession(source)
    const empty = emptyResultSelection()
    const fullCalls = () => calls.filter((call) => call.method === 'selection')
    const statusCalls = () =>
      calls.filter((call) => call.method === 'selectionStatuses')
    const allPaths = (
      window: Awaited<ReturnType<typeof session.treeWindow>>,
    ) => [window.root.path, ...window.rows.map((row) => row.path)]

    // A cold expansion needs statuses only: no global summary.
    const first = await session.treeWindow(
      treeQuery(['/volume/folder'], 0, empty),
    )
    expect(fullCalls()).toHaveLength(0)
    expect(statusCalls()).toHaveLength(1)
    expect(statusCalls()[0]?.paths).toContain('/volume')
    expect(session.stats().selectionStatusMisses).toBe(1)

    // Warm repeats are free; the empty UI selection short-circuits before the
    // cache, so no summary is requested for it.
    await session.treeWindow(treeQuery(['/volume/folder'], 0, empty))
    expect(fullCalls()).toHaveLength(0)
    expect(statusCalls()).toHaveLength(1)

    // A positive identity reads the authoritative summary exactly once.
    const toggled = includeResultPath(empty, '/volume/folder/large.bin')
    await session.treeSelection(toggled, allPaths(first))
    expect(fullCalls()).toHaveLength(1)
    await session.treeSelection(toggled, allPaths(first))
    expect(fullCalls()).toHaveLength(1)
    expect(session.stats().selectionHits).toBeGreaterThan(0)

    // Expanding under the cached summary reads only the new rows.
    const expanded = await session.treeWindow(
      treeQuery(['/volume/folder', '/volume/folder/sub'], 0, toggled),
    )
    expect(fullCalls()).toHaveLength(1)
    expect(statusCalls()).toHaveLength(2)
    expect(statusCalls()[1]?.paths).toEqual(['/volume/folder/sub/deep.bin'])
    await session.treeSelection(toggled, allPaths(expanded))
    expect(fullCalls()).toHaveLength(1)
    expect(statusCalls()).toHaveLength(2)

    // Returning to the empty identity still never asks for a summary.
    await session.treeWindow(
      treeQuery(['/volume/folder', '/volume/folder/sub'], 0, empty),
    )
    expect(fullCalls()).toHaveLength(1)
    expect(statusCalls()).toHaveLength(3)
    expect(statusCalls()[2]?.paths).toEqual(['/volume/folder/sub/deep.bin'])
    expect(session.stats().selectionMisses).toBe(1)
    expect(session.stats().selectionStatusMisses).toBe(3)
    session.dispose()
  })

  it('retries a failed selection read and dedupes concurrent ones', async () => {
    const model = smallNestedModel()
    let remainingFailures = 1
    let selectionCalls = 0
    const source: ResultTreeCacheSource = {
      rootPath: '/volume',
      async childrenPage(query) {
        return structuredClone(model.treeChildren(query))
      },
      async reveal(query) {
        return structuredClone(model.treeReveal(query))
      },
      async selection(selection, paths) {
        selectionCalls += 1
        if (remainingFailures > 0) {
          remainingFailures -= 1
          throw new Error('selection unavailable')
        }
        return structuredClone(model.treeSelection(selection, paths))
      },
    }
    const session = createResultTreeCacheSession(source)
    const selection = includeResultPath(
      emptyResultSelection(),
      '/volume/folder/large.bin',
    )
    const paths = [
      '/volume/folder',
      '/volume/folder/large.bin',
      '/volume/folder/small.bin',
    ]

    const first = session.treeSelection(selection, paths)
    const second = session.treeSelection(selection, paths)
    await expect(first).rejects.toThrow(/selection unavailable/)
    await expect(second).rejects.toThrow(/selection unavailable/)
    expect(selectionCalls).toBe(1)

    // A failed inflight entry is released, so the next read retries once.
    const retried = await session.treeSelection(selection, paths)
    expect(selectionCalls).toBe(2)
    expect(retried).toEqual(model.treeSelection(selection, paths))

    // The successful result is resident, so a repeat read is a hit.
    const concurrent = await Promise.all([
      session.treeSelection(selection, paths),
      session.treeSelection(selection, paths),
    ])
    expect(selectionCalls).toBe(2)
    expect(concurrent[0]).toEqual(retried)
    expect(concurrent[1]).toEqual(retried)
    session.dispose()
  })

  it('retries a failed status-only read and dedupes concurrent composes', async () => {
    const model = smallNestedModel()
    let remainingFailures = 1
    let statusCalls = 0
    let releaseGate: () => void = () => {}
    const gate = new Promise<void>((resolve) => {
      releaseGate = resolve
    })
    let gated = false
    const source: ResultTreeCacheSource = {
      rootPath: '/volume',
      async childrenPage(query) {
        return structuredClone(model.treeChildren(query))
      },
      async reveal(query) {
        return structuredClone(model.treeReveal(query))
      },
      async selection(selection, paths) {
        return structuredClone(model.treeSelection(selection, paths))
      },
      async selectionStatuses(selection, paths) {
        statusCalls += 1
        if (remainingFailures > 0) {
          remainingFailures -= 1
          throw new Error('statuses unavailable')
        }
        if (!gated) {
          gated = true
          await gate
        }
        return structuredClone(model.treeSelectionStatuses(selection, paths))
      },
    }
    const session = createResultTreeCacheSession(source)
    const query = treeQuery(['/volume/folder'], 0, emptyResultSelection())

    await expect(session.treeWindow(query)).rejects.toThrow(
      /statuses unavailable/,
    )
    expect(statusCalls).toBe(1)

    // Concurrent composes share one status-only inflight entry.
    const first = session.treeWindow(query)
    const second = session.treeWindow(query)
    await Promise.resolve()
    releaseGate()
    await expect(Promise.all([first, second])).resolves.toEqual([
      model.treeWindow(query),
      model.treeWindow(query),
    ])
    expect(statusCalls).toBe(2)
    session.dispose()
  })

  it('derives the root mixed state from status-only reads', async () => {
    const model = smallNestedModel()
    const { source } = instrumentWithStatuses(model)
    const session = createResultTreeCacheSession(source)
    const selection = includeResultPath(
      emptyResultSelection(),
      '/volume/folder/large.bin',
    )
    const query = treeQuery(['/volume/folder'], 0, selection)

    const window = await session.treeWindow(query)
    expect(window).toEqual(model.treeWindow(query))
    expect(window.root.selectionState).toBe('mixed')
    expect(session.stats().selectionMisses).toBe(0)
    session.dispose()
  })

  it('recomposes valid windows when selection scopes are oversized', async () => {
    const model = smallNestedModel()
    const { source, calls } = instrumentWithStatuses(model)
    const session = createResultTreeCacheSession(source, {
      selectionMaxBytes: 1,
    })
    const query = treeQuery(['/volume/folder'], 0, emptyResultSelection())

    const first = await session.treeWindow(query)
    expect(first).toEqual(model.treeWindow(query))
    const afterFirst = calls.filter(
      (call) => call.method === 'selectionStatuses',
    ).length

    // Nothing is retained, so the working map still composes the next window.
    const second = await session.treeWindow(query)
    expect(second).toEqual(model.treeWindow(query))
    expect(
      calls.filter((call) => call.method === 'selectionStatuses').length,
    ).toBe(afterFirst + 1)
    expect(calls.filter((call) => call.method === 'selection').length).toBe(0)
    expect(session.stats().selectionContextBytes).toBe(0)
    session.dispose()
  })

  it('recomposes with status-only reads after the scope LRU evicts', async () => {
    const model = smallNestedModel()
    const { source, calls } = instrumentWithStatuses(model)
    const session = createResultTreeCacheSession(source)
    const query = treeQuery(['/volume/folder'], 0, emptyResultSelection())

    await session.treeWindow(query)
    // Five identities are outside the four retained selection scopes, so the
    // original empty scope is evicted.
    for (let index = 0; index < 5; index += 1) {
      await session.treeSelection(
        includeResultPath(
          emptyResultSelection(),
          `/volume/folder/large-${index}.bin`,
        ),
        ['/volume/folder'],
      )
    }
    expect(session.stats().selectionScopeEvictions).toBeGreaterThan(0)

    const statusBefore = calls.filter(
      (call) => call.method === 'selectionStatuses',
    ).length
    const window = await session.treeWindow(query)
    expect(window).toEqual(model.treeWindow(query))
    expect(
      calls.filter((call) => call.method === 'selectionStatuses').length,
    ).toBe(statusBefore + 1)
    session.dispose()
  })
})
