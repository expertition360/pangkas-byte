import { describe, expect, it } from 'vitest'
import type { DirNode, ScanResult, TreeNode } from './scan-wire'
import {
  emptyResultSelection,
  PreparedResultModel,
  type ResultFilter,
  type ResultSelection,
  type ResultTreeChildrenQuery,
  type ResultTreeQuery,
} from './result-model'
import {
  createResultTreeCacheSession,
  type ResultTreeCacheSource,
} from './result-tree-cache'

const systemInfo = {
  homePath: '/Users/demo',
  platform: 'darwin' as const,
  nowEpochSecs: 1_700_000_000,
}

function fileNode(
  path: string,
  logicalBytes: number,
  modifiedTime = 1_600_000_000,
): TreeNode {
  return {
    kind: 'file',
    file: {
      path,
      logicalBytes,
      allocatedBytes: logicalBytes,
      modifiedTime,
      isSymlink: false,
      duplicateLink: false,
      countsTowardUnique: true,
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
          : child.file.logicalBytes),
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

function scan(root: DirNode): ScanResult {
  return {
    root,
    cancelled: false,
    entriesSeen: root.directories + root.notableFiles,
    policySkips: 0,
    durationMs: 1,
    gaps: [],
    gapOverflow: 0,
    scanId: 'scan-pressure',
  }
}

function makeModel(root: DirNode): PreparedResultModel {
  return new PreparedResultModel(scan(root), systemInfo, {
    staleDays: 90,
    largeMb: 100,
  })
}

interface RecordedCall {
  method: 'childrenPage' | 'reveal' | 'selection'
  detail: unknown
}

function instrument(model: PreparedResultModel) {
  const calls: RecordedCall[] = []
  const source: ResultTreeCacheSource = {
    rootPath: '/volume',
    async childrenPage(query) {
      calls.push({ method: 'childrenPage', detail: query })
      return structuredClone(model.treeChildren(query))
    },
    async reveal(query) {
      calls.push({ method: 'reveal', detail: query })
      return structuredClone(model.treeReveal(query))
    },
    async selection(selection, paths) {
      calls.push({
        method: 'selection',
        detail: { selection, paths: [...paths] },
      })
      return structuredClone(model.treeSelection(selection, paths))
    },
  }
  return { source, calls }
}

function treeQuery(
  expandedPaths: string[],
  pageIndex: number,
  selection: ResultSelection = emptyResultSelection(),
  filter: ResultFilter = 'all',
  revealPath: string | null = null,
): ResultTreeQuery {
  return { filter, expandedPaths, pageIndex, selection, revealPath }
}

function countMethod(
  calls: RecordedCall[],
  method: RecordedCall['method'],
): number {
  return calls.filter((call) => call.method === method).length
}

describe('result tree cache pressure', () => {
  it('keeps forty expanded folders bounded and warm repeats cheap', async () => {
    const folders: TreeNode[] = Array.from(
      { length: 40 },
      (_, folderIndex) => ({
        kind: 'dir',
        dir: directory(
          `/volume/d${folderIndex}`,
          Array.from({ length: 100 }, (_, fileIndex) =>
            fileNode(
              `/volume/d${folderIndex}/f${fileIndex}.bin`,
              10_000 - fileIndex,
            ),
          ),
        ),
      }),
    )
    const model = makeModel(directory('/volume', folders))
    const { source, calls } = instrument(model)
    const session = createResultTreeCacheSession(source)
    const expanded = folders.map((folder) =>
      folder.kind === 'dir' ? folder.dir.path : '',
    )
    const query = treeQuery(expanded, 0)

    const window = await session.treeWindow(query)
    expect(window).toEqual(model.treeWindow(query))
    expect(countMethod(calls, 'reveal')).toBe(40)
    expect(countMethod(calls, 'childrenPage')).toBeLessThanOrEqual(50)
    expect(calls.length).toBeLessThanOrEqual(100)

    const before = calls.length
    const warm = await session.treeWindow(query)
    expect(warm).toEqual(model.treeWindow(query))
    expect(calls.length - before).toBeLessThanOrEqual(4)
    session.dispose()
  })

  it('composes windows under a row budget smaller than one page', async () => {
    const model = makeModel(
      directory('/volume', [
        {
          kind: 'dir',
          dir: directory(
            '/volume/wide',
            Array.from({ length: 120 }, (_, index) =>
              fileNode(`/volume/wide/f${index}.bin`, 1_000 - index),
            ),
          ),
        },
      ]),
    )
    const { source, calls } = instrument(model)
    const session = createResultTreeCacheSession(source, { maxRows: 50 })
    const pageZero = treeQuery(['/volume/wide'], 0)
    const pageOne = treeQuery(['/volume/wide'], 1)

    const zero = await session.treeWindow(pageZero)
    expect(zero).toEqual(model.treeWindow(pageZero))
    expect(calls.length).toBeLessThanOrEqual(8)
    const between = calls.length
    const one = await session.treeWindow(pageOne)
    expect(one).toEqual(model.treeWindow(pageOne))
    expect(calls.length - between).toBeLessThanOrEqual(8)
    const repeat = await session.treeWindow(pageZero)
    expect(repeat).toEqual(model.treeWindow(pageZero))
    expect(session.stats().residentRows).toBeLessThanOrEqual(50)
    session.dispose()
  })

  it('reveals a deep target under a row budget smaller than one page', async () => {
    const model = makeModel(
      directory('/volume', [
        {
          kind: 'dir',
          dir: directory('/volume/folder', [
            {
              kind: 'dir',
              dir: directory(
                '/volume/folder/sub',
                Array.from({ length: 120 }, (_, index) =>
                  fileNode(`/volume/folder/sub/f${index}.bin`, 1_000 - index),
                ),
              ),
            },
          ]),
        },
      ]),
    )
    const { source, calls } = instrument(model)
    const session = createResultTreeCacheSession(source, { maxRows: 50 })
    const query = treeQuery(
      ['/volume/folder', '/volume/folder/sub'],
      0,
      emptyResultSelection(),
      'all',
      '/volume/folder/sub/f99.bin',
    )
    const window = await session.treeWindow(query)
    expect(window).toEqual(model.treeWindow(query))
    expect(window.reveal?.visibleIndex).toBe(
      model.treeWindow(query).reveal?.visibleIndex,
    )
    expect(calls.length).toBeLessThanOrEqual(12)
    session.dispose()
  })

  it('rejects invalid numeric budgets before any source call', () => {
    const model = makeModel(
      directory('/volume', [fileNode('/volume/a.bin', 1)]),
    )
    const { source, calls } = instrument(model)
    expect(() => createResultTreeCacheSession(source, { maxRows: 0 })).toThrow(
      RangeError,
    )
    expect(() =>
      createResultTreeCacheSession(source, { maxBytes: -1 }),
    ).toThrow(RangeError)
    expect(() =>
      createResultTreeCacheSession(source, { metadataMaxBytes: 0 }),
    ).toThrow(RangeError)
    expect(calls).toEqual([])
  })

  it('retains a five-thousand-path selection once and reuses immutable pages', async () => {
    const model = makeModel(
      directory('/volume', [
        {
          kind: 'dir',
          dir: directory(
            '/volume/d0',
            Array.from({ length: 120 }, (_, index) =>
              fileNode(`/volume/d0/f${index}.bin`, 1_000 - index),
            ),
          ),
        },
      ]),
    )
    const { source, calls } = instrument(model)
    const session = createResultTreeCacheSession(source)
    const included = Array.from(
      { length: 5_000 },
      (_, index) => `/volume/d0/f${index}.bin`,
    )
    const base = treeQuery(['/volume/d0'], 0, {
      matchingFilters: [],
      includedPaths: included.slice(0, 100),
      excludedPaths: [],
    })

    await session.treeWindow(base)
    const childrenBefore = countMethod(calls, 'childrenPage')
    const scopeAfterFirst = session.stats().selectionContextBytes
    expect(scopeAfterFirst).toBeGreaterThan(0)

    for (let revision = 1; revision <= 8; revision += 1) {
      const selection: ResultSelection = {
        matchingFilters: [],
        includedPaths: included.slice(0, 100 + revision),
        excludedPaths: [],
      }
      const query = { ...base, selection }
      const window = await session.treeWindow(query)
      expect(window).toEqual(model.treeWindow(query))
    }

    const stats = session.stats()
    expect(countMethod(calls, 'childrenPage')).toBe(childrenBefore)
    const identityBounds = 4 * 2 * 70_000 + 4 * 120 * 200 + 4 * 128
    expect(stats.selectionContextBytes).toBeLessThanOrEqual(identityBounds)
    session.dispose()
  })

  it('keeps concurrent selections from leaking authoritative statuses', async () => {
    const model = makeModel(
      directory('/volume', [
        {
          kind: 'dir',
          dir: directory('/volume/folder', [
            fileNode('/volume/folder/a.bin', 200),
            fileNode('/volume/folder/b.bin', 100),
          ]),
        },
      ]),
    )
    const waiters: Array<() => void> = []
    const source: ResultTreeCacheSource = {
      rootPath: '/volume',
      async childrenPage(query) {
        return structuredClone(model.treeChildren(query))
      },
      async reveal(query) {
        return structuredClone(model.treeReveal(query))
      },
      selection(selection, paths) {
        return new Promise((resolve) => {
          waiters.push(() =>
            resolve(structuredClone(model.treeSelection(selection, paths))),
          )
        })
      },
    }
    const session = createResultTreeCacheSession(source)
    const selectionA: ResultSelection = {
      matchingFilters: [],
      includedPaths: ['/volume/folder/a.bin'],
      excludedPaths: [],
    }
    const selectionB: ResultSelection = {
      matchingFilters: [],
      includedPaths: ['/volume/folder/b.bin'],
      excludedPaths: [],
    }
    const queryA = treeQuery(['/volume/folder'], 0, selectionA)
    const queryB = treeQuery(['/volume/folder'], 0, selectionB)

    const pendingA = session.treeWindow(queryA)
    const pendingB = session.treeWindow(queryB)
    await new Promise((resolve) => setTimeout(resolve, 0))
    for (const release of waiters.splice(0)) release()
    const [windowA, windowB] = await Promise.all([pendingA, pendingB])
    expect(windowA).toEqual(model.treeWindow(queryA))
    expect(windowB).toEqual(model.treeWindow(queryB))
    const windowBAgain = await session.treeWindow(queryB)
    expect(windowBAgain).toEqual(model.treeWindow(queryB))
    session.dispose()
  })

  it('reports queryable children while keeping omission warnings', () => {
    const folded = directory('/volume/folded', [
      fileNode('/volume/folded/known.bin', 10),
    ])
    folded.logicalBytes += 30
    folded.foldedFiles = 2
    folded.foldedBytes = 30
    const root = directory('/volume', [{ kind: 'dir', dir: folded }])
    root.foldedFiles = folded.foldedFiles
    root.foldedBytes = folded.foldedBytes
    const model = makeModel(root)
    const selection = emptyResultSelection()

    const foldedChildren = model.treeChildren({
      parentPath: '/volume/folded',
      filter: 'large',
      pageIndex: 0,
    })
    expect(foldedChildren.rows).toEqual([])
    expect(foldedChildren.parent.hasChildren).toBe(false)
    expect(foldedChildren.parent.childrenComplete).toBe(false)
    expect(foldedChildren.parent.omittedChildrenCount).toBe(2)
    expect(foldedChildren.parent.omissionReason).toBe('folded')

    const filteredWindow = model.treeWindow(
      treeQuery(['/volume/folded'], 0, selection, 'large'),
    )
    expect(filteredWindow.rows).toEqual([])
    const filteredRoot = model.treeChildren({
      parentPath: '/volume',
      filter: 'large',
      pageIndex: 0,
    })
    expect(filteredRoot.parent.hasChildren).toBe(false)
    expect(filteredRoot.parent.omissionReason).toBeNull()

    const allWindow = model.treeWindow(treeQuery(['/volume/folded'], 0))
    const allFolded = allWindow.rows.find(
      (row) => row.path === '/volume/folded',
    )
    expect(allFolded?.hasChildren).toBe(true)
    expect(allFolded?.childrenComplete).toBe(false)
    expect(allFolded?.omittedChildrenCount).toBe(2)
  })

  it('caps every background job centrally and lets foreground win', async () => {
    const folders: TreeNode[] = Array.from(
      { length: 80 },
      (_, folderIndex) => ({
        kind: 'dir',
        dir: directory(`/volume/d${folderIndex}`, [
          fileNode(`/volume/d${folderIndex}/a.bin`, 10),
        ]),
      }),
    )
    const model = makeModel(directory('/volume', folders))
    const waiters: Array<() => void> = []
    let gated = true
    const source: ResultTreeCacheSource = {
      rootPath: '/volume',
      childrenPage(query) {
        if (!gated) {
          return Promise.resolve(structuredClone(model.treeChildren(query)))
        }
        return new Promise((resolve) => {
          waiters.push(() =>
            resolve(structuredClone(model.treeChildren(query))),
          )
        })
      },
      async reveal(query) {
        return structuredClone(model.treeReveal(query))
      },
      async selection(selection, paths) {
        return structuredClone(model.treeSelection(selection, paths))
      },
    }
    const session = createResultTreeCacheSession(source, {
      prefetchConcurrency: 1,
      foregroundConcurrency: 1,
    })
    const queries: ResultTreeChildrenQuery[] = Array.from(
      { length: 80 },
      (_, index) => ({
        parentPath: `/volume/d${index}`,
        filter: 'all',
        pageIndex: 0,
      }),
    )
    session.prefetchChildren(queries)
    await new Promise((resolve) => setTimeout(resolve, 0))
    expect(session.stats().prefetchDropped).toBeGreaterThanOrEqual(10)
    const startedBeforeForeground = session.stats().prefetchStarted
    expect(startedBeforeForeground).toBeLessThanOrEqual(1)

    gated = false
    for (const release of waiters.splice(0)) release()
    const foreground = await session.childrenPage(queries[79])
    expect(foreground.parentPath).toBe('/volume/d79')
    expect(foreground.rows).toHaveLength(1)
    session.dispose()
  })

  it('clamps out-of-range pages and serves the canonical page from cache', async () => {
    const model = makeModel(
      directory('/volume', [
        {
          kind: 'dir',
          dir: directory(
            '/volume/wide',
            Array.from({ length: 150 }, (_, index) =>
              fileNode(`/volume/wide/f${index}.bin`, 1_000 - index),
            ),
          ),
        },
      ]),
    )
    const { source, calls } = instrument(model)
    const session = createResultTreeCacheSession(source)
    const first = await session.childrenPage({
      parentPath: '/volume/wide',
      filter: 'all',
      pageIndex: 99,
    })
    expect(first.pageIndex).toBe(1)
    expect(countMethod(calls, 'childrenPage')).toBe(1)
    const canonical = await session.childrenPage({
      parentPath: '/volume/wide',
      filter: 'all',
      pageIndex: 1,
    })
    expect(canonical).toEqual(first)
    expect(countMethod(calls, 'childrenPage')).toBe(1)
    session.dispose()
  })

  it('does not reread on repeated navigation cycles', async () => {
    const model = makeModel(
      directory('/volume', [
        {
          kind: 'dir',
          dir: directory(
            '/volume/first',
            Array.from({ length: 120 }, (_, index) =>
              fileNode(`/volume/first/f${index}.bin`, 1_000 - index),
            ),
          ),
        },
        {
          kind: 'dir',
          dir: directory(
            '/volume/second',
            Array.from({ length: 120 }, (_, index) =>
              fileNode(`/volume/second/f${index}.bin`, 2_000 - index),
            ),
          ),
        },
      ]),
    )
    const { source, calls } = instrument(model)
    const session = createResultTreeCacheSession(source)
    const expanded = ['/volume/first', '/volume/second']
    const cycle = [
      treeQuery(expanded, 0),
      treeQuery(expanded, 1),
      treeQuery([], 0),
      treeQuery(expanded, 0),
    ]

    for (const query of cycle) {
      const window = await session.treeWindow(query)
      expect(window).toEqual(model.treeWindow(query))
    }
    const afterFirstCycle = calls.length
    for (const query of cycle) {
      const window = await session.treeWindow(query)
      expect(window).toEqual(model.treeWindow(query))
    }
    expect(calls.length).toBe(afterFirstCycle)
    session.dispose()
  })

  it('accounts every retained selection scope, not every status key', async () => {
    const model = makeModel(
      directory('/volume', [
        fileNode('/volume/a.bin', 10),
        fileNode('/volume/b.bin', 10),
      ]),
    )
    const { source } = instrument(model)
    const session = createResultTreeCacheSession(source)
    for (let revision = 0; revision < 12; revision += 1) {
      const selection: ResultSelection = {
        matchingFilters: [],
        includedPaths:
          revision % 2 === 0 ? ['/volume/a.bin'] : ['/volume/b.bin'],
        excludedPaths: [],
      }
      const query = treeQuery([], 0, selection)
      const window = await session.treeWindow(query)
      expect(window).toEqual(model.treeWindow(query))
    }
    const stats = session.stats()
    expect(stats.selectionContextBytes).toBeGreaterThan(0)
    expect(stats.selectionContextBytes).toBeLessThanOrEqual(4_096)
    expect(stats.residentBytes).toBe(
      stats.payloadBytes + stats.metadataBytes + stats.selectionContextBytes,
    )
    session.dispose()
  })

  it('bounds one active identity across twenty thousand browsed paths', async () => {
    const model = makeModel(
      directory('/volume', [
        {
          kind: 'dir',
          dir: directory(
            '/volume/flat',
            Array.from({ length: 20_000 }, (_, index) =>
              fileNode(`/volume/flat/f${index}.bin`, 100_000 - index),
            ),
          ),
        },
      ]),
    )
    const { source } = instrument(model)
    const selectionBudget = 64 * 1024
    const session = createResultTreeCacheSession(source, {
      selectionMaxBytes: selectionBudget,
    })
    const selection = emptyResultSelection()
    const query = (pageIndex: number): ResultTreeQuery =>
      treeQuery(['/volume/flat'], pageIndex, selection)

    for (let pageIndex = 0; pageIndex < 200; pageIndex += 1) {
      const window = await session.treeWindow(query(pageIndex))
      expect(window).toEqual(model.treeWindow(query(pageIndex)))
    }
    const afterFirstPass = session.stats()
    expect(afterFirstPass.selectionContextBytes).toBeLessThanOrEqual(
      selectionBudget,
    )
    expect(afterFirstPass.selectionStatuses).toBeLessThanOrEqual(700)
    expect(afterFirstPass.selectionStatusEvictions).toBeGreaterThan(0)

    for (let pageIndex = 0; pageIndex < 50; pageIndex += 1) {
      await session.treeWindow(query(pageIndex))
    }
    const afterRevisit = session.stats()
    expect(afterRevisit.selectionContextBytes).toBeLessThanOrEqual(
      selectionBudget,
    )
    expect(afterRevisit.selectionStatuses).toBeLessThanOrEqual(700)
    session.dispose()
  })

  it('refetches only evicted statuses when revisiting browsed rows', async () => {
    const model = makeModel(
      directory('/volume', [
        {
          kind: 'dir',
          dir: directory(
            '/volume/flat',
            Array.from({ length: 300 }, (_, index) =>
              fileNode(`/volume/flat/f${index}.bin`, 10_000 - index),
            ),
          ),
        },
      ]),
    )
    const { source, calls } = instrument(model)
    const session = createResultTreeCacheSession(source, {
      selectionMaxBytes: 1_024,
    })
    const selection = emptyResultSelection()
    const pages = [0, 1, 2]

    for (const pageIndex of pages) {
      const window = await session.treeWindow(
        treeQuery(['/volume/flat'], pageIndex, selection),
      )
      expect(window).toEqual(
        model.treeWindow(treeQuery(['/volume/flat'], pageIndex, selection)),
      )
    }
    const childrenAfterFirstPass = countMethod(calls, 'childrenPage')
    const selectionAfterFirstPass = countMethod(calls, 'selection')

    for (const pageIndex of pages) {
      const window = await session.treeWindow(
        treeQuery(['/volume/flat'], pageIndex, selection),
      )
      expect(window).toEqual(
        model.treeWindow(treeQuery(['/volume/flat'], pageIndex, selection)),
      )
    }
    expect(countMethod(calls, 'childrenPage')).toBe(childrenAfterFirstPass)
    expect(countMethod(calls, 'selection')).toBeGreaterThan(
      selectionAfterFirstPass,
    )
    session.dispose()
  })

  it('composes windows when the selection budget retains nothing', async () => {
    const model = makeModel(
      directory('/volume', [
        {
          kind: 'dir',
          dir: directory(
            '/volume/wide',
            Array.from({ length: 120 }, (_, index) =>
              fileNode(`/volume/wide/f${index}.bin`, 1_000 - index),
            ),
          ),
        },
      ]),
    )
    const { source, calls } = instrument(model)
    const session = createResultTreeCacheSession(source, {
      selectionMaxBytes: 1,
    })
    const query = treeQuery(['/volume/wide'], 0)

    const first = await session.treeWindow(query)
    expect(first).toEqual(model.treeWindow(query))
    expect(calls.length).toBeLessThanOrEqual(8)
    expect(session.stats().selectionContextBytes).toBe(0)
    expect(session.peekTreeWindow(query)).toBeNull()

    const second = await session.treeWindow(query)
    expect(second).toEqual(model.treeWindow(query))
    expect(calls.length).toBeLessThanOrEqual(16)
    session.dispose()
  })

  it('accepts a selection whose identity alone exceeds the budget', async () => {
    const model = makeModel(
      directory('/volume', [
        {
          kind: 'dir',
          dir: directory('/volume/folder', [
            fileNode('/volume/folder/a.bin', 20),
            fileNode('/volume/folder/b.bin', 10),
          ]),
        },
      ]),
    )
    const { source, calls } = instrument(model)
    const session = createResultTreeCacheSession(source, {
      selectionMaxBytes: 1_024,
    })
    const hugePath = `/volume/${'x'.repeat(100_000)}`
    const selection: ResultSelection = {
      matchingFilters: [],
      includedPaths: [hugePath],
      excludedPaths: [],
    }
    const query = treeQuery(['/volume/folder'], 0, selection)

    const first = await session.treeWindow(query)
    expect(first).toEqual(model.treeWindow(query))
    expect(session.stats().selectionContextBytes).toBe(0)
    expect(session.stats().selectionStatuses).toBe(0)

    const selectionCalls = countMethod(calls, 'selection')
    const second = await session.treeWindow(query)
    expect(second).toEqual(model.treeWindow(query))
    expect(countMethod(calls, 'selection')).toBeGreaterThan(selectionCalls)
    session.dispose()
  })

  it('drops whole old scopes before the active window statuses', async () => {
    const model = makeModel(
      directory('/volume', [
        {
          kind: 'dir',
          dir: directory(
            '/volume/flat',
            Array.from({ length: 300 }, (_, index) =>
              fileNode(`/volume/flat/f${index}.bin`, 10_000 - index),
            ),
          ),
        },
      ]),
    )
    const { source, calls } = instrument(model)
    const session = createResultTreeCacheSession(source, {
      selectionMaxBytes: 24 * 1024,
    })
    const selectionA: ResultSelection = {
      matchingFilters: [],
      includedPaths: ['/volume/flat/f0.bin'],
      excludedPaths: [],
    }
    const selectionB: ResultSelection = {
      matchingFilters: [],
      includedPaths: ['/volume/flat/f1.bin'],
      excludedPaths: [],
    }

    for (const pageIndex of [0, 1, 2]) {
      await session.treeWindow(
        treeQuery(['/volume/flat'], pageIndex, selectionA),
      )
    }
    for (const pageIndex of [0, 1, 2]) {
      await session.treeWindow(
        treeQuery(['/volume/flat'], pageIndex, selectionB),
      )
    }
    const stats = session.stats()
    expect(stats.selectionStatusEvictions).toBeGreaterThan(0)
    expect(stats.selectionScopeEvictions).toBeGreaterThanOrEqual(1)

    const beforeB = countMethod(calls, 'selection')
    await session.treeWindow(treeQuery(['/volume/flat'], 2, selectionB))
    expect(countMethod(calls, 'selection')).toBe(beforeB)

    const beforeA = countMethod(calls, 'selection')
    await session.treeWindow(treeQuery(['/volume/flat'], 2, selectionA))
    expect(countMethod(calls, 'selection')).toBeGreaterThan(beforeA)
    session.dispose()
  })

  it('releases all selection retention on dispose', async () => {
    const model = makeModel(
      directory('/volume', [
        {
          kind: 'dir',
          dir: directory(
            '/volume/flat',
            Array.from({ length: 300 }, (_, index) =>
              fileNode(`/volume/flat/f${index}.bin`, 10_000 - index),
            ),
          ),
        },
      ]),
    )
    const { source } = instrument(model)
    const session = createResultTreeCacheSession(source)
    await session.treeWindow(treeQuery(['/volume/flat'], 0))
    expect(session.stats().selectionStatuses).toBeGreaterThan(0)

    session.dispose()
    const stats = session.stats()
    expect(stats.disposed).toBe(true)
    expect(stats.selectionContextBytes).toBe(0)
    expect(stats.selectionStatuses).toBe(0)
    expect(stats.residentRows).toBe(0)
    expect(stats.residentBytes).toBe(0)
  })
})
