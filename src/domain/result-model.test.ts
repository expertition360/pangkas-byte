import { describe, expect, it } from 'vitest'
import { Option } from 'effect'
import type { DirNode, FileNode, ScanResult, TreeNode } from './scan-wire'
import {
  CLEANUP_REVIEW_BATCH_SIZE,
  compareResultTreeSiblingNames,
  deselectResultPath,
  emptyResultSelection,
  excludeResultPath,
  includeMatchingFilter,
  includeResultPath,
  PreparedResultModel,
  removeMatchingFilter,
  resultPathIsProperDescendant,
  resultSelectionStatusPaths,
} from './result-model'
import {
  decodeResultWorkerCommand,
  decodeResultWorkerRequestIdentity,
  decodeResultWorkerResponse,
  decodeResultSelectionView,
} from './result-worker-protocol'

const systemInfo = {
  homePath: '/Users/demo',
  platform: 'darwin' as const,
  nowEpochSecs: 1_700_000_000,
}

function fileNode(
  path: string,
  logicalBytes: number,
  countsTowardUnique = true,
): TreeNode {
  return {
    kind: 'file',
    file: {
      path,
      logicalBytes,
      allocatedBytes: logicalBytes,
      modifiedTime: 1_600_000_000,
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

function largeFlatScan(itemCount: number): ScanResult {
  const children: TreeNode[] = Array.from({ length: itemCount }, (_, index) => {
    const logicalBytes = index + 1
    const value: FileNode = {
      path: `/volume/item-${index}.bin`,
      logicalBytes,
      allocatedBytes: logicalBytes,
      modifiedTime: 1_600_000_000,
      isSymlink: false,
      duplicateLink: false,
      countsTowardUnique: true,
    }
    return { kind: 'file', file: value }
  })
  const logicalBytes = (itemCount * (itemCount + 1)) / 2
  const root: DirNode = {
    path: '/volume',
    logicalBytes,
    allocatedBytes: logicalBytes,
    allocatedKnown: true,
    notableFiles: itemCount,
    directories: 0,
    foldedFiles: 0,
    foldedBytes: 0,
    ageBands: [
      { files: 0, bytes: 0 },
      { files: 0, bytes: 0 },
    ],
    unknownGaps: 131,
    estimated: false,
    children,
  }
  return {
    root,
    cancelled: true,
    entriesSeen: itemCount,
    policySkips: 4,
    durationMs: 1,
    gaps: Array.from({ length: 120 }, (_, index) => ({
      path: `/private/${index}`,
      status: 'permission_denied' as const,
    })),
    gapOverflow: 7,
    scanId: null,
  }
}

describe('result path ancestry', () => {
  it('keeps proper descendants inside path boundaries', () => {
    expect(
      resultPathIsProperDescendant('/Users/demo', '/Users/demo/.npm'),
    ).toBe(true)
    expect(
      resultPathIsProperDescendant('/Users/demo/.npm', '/Users/demo/.npm2'),
    ).toBe(false)
    expect(
      resultPathIsProperDescendant('/Users/demo/.npm', '/Users/demo/.npm'),
    ).toBe(false)
    expect(
      resultPathIsProperDescendant(
        '/Users/demo/.npm/',
        '/Users/demo/.npm/cache',
      ),
    ).toBe(true)
    expect(
      resultPathIsProperDescendant(
        '/Users/demo/.npm',
        '/Users/demo/.NPM/cache',
        true,
      ),
    ).toBe(true)
    expect(
      resultPathIsProperDescendant(
        '/Users/demo/.npm',
        '/Users/demo/.NPM',
        true,
      ),
    ).toBe(false)
  })
})

describe('PreparedResultModel', () => {
  it('counts one policy skip as one unknown gap', () => {
    const result = scanWithRoot(directory('/Users/demo', []))
    result.root.unknownGaps = 1
    result.policySkips = 1
    result.gaps = [
      {
        path: '/Users/demo/Library/CloudStorage',
        status: 'skipped',
      },
    ]

    const model = new PreparedResultModel(result, systemInfo, {
      staleDays: 90,
      largeMb: 100,
    })

    expect(model.ready().unknownGapTotal).toBe(1)
  })

  it('keeps a 100,000-item result behind bounded query responses', () => {
    const model = new PreparedResultModel(largeFlatScan(100_000), systemInfo, {
      staleDays: 90,
      largeMb: 0,
    })

    const ready = model.ready()
    expect(ready.summary.total).toBe(100_000)
    expect(ready.scanId).toBeNull()
    expect(ready.page.rows).toHaveLength(100)
    expect(ready.page.pageCount).toBe(1_000)
    expect(ready.page.rows[0]?.path).toBe('/volume/item-99999.bin')
    expect(ready.treemap.cells.length).toBeLessThanOrEqual(140)
    expect(ready.treemap.cells.length).toBeGreaterThan(0)
    expect(
      ready.treemap.cells.some((cell) =>
        cell.path.endsWith('\u0000detail-threshold'),
      ),
    ).toBe(true)
    expect(ready.treemap.hiddenItems).toBeGreaterThan(99_000)
    expect(ready.gaps).toHaveLength(100)
    expect(ready.gapTotal).toBe(131)
    expect(ready.unknownGapTotal).toBe(131)
    expect(ready.policySkips).toBe(4)
    expect(ready.cancelled).toBe(true)
    expect(ready.incomplete).toBe(true)

    const finalPage = model.page('all', 999)
    expect(finalPage.rows).toHaveLength(100)
    expect(finalPage.from).toBe(99_901)
    expect(model.receipt('/volume/item-50000.bin')?.path).toBe(
      '/volume/item-50000.bin',
    )
    expect(() => model.page('all', Number.NaN)).toThrow(/integer/)
  })

  it('normalizes cleanup review to an ancestor-descendant antichain', () => {
    const leaf = fileNode('/Users/demo/.npm/_cacache/index.json', 200)
    const cache = directory('/Users/demo/.npm/_cacache', [leaf])
    const npm = directory('/Users/demo/.npm', [{ kind: 'dir', dir: cache }])
    const model = new PreparedResultModel(
      scanWithRoot(directory('/Users/demo', [{ kind: 'dir', dir: npm }])),
      systemInfo,
      { staleDays: 90, largeMb: 100 },
    )

    const review = model.review([
      '/Users/demo/.npm/_cacache/index.json',
      '/Users/demo/.npm',
      '/Users/demo/.npm/_cacache',
      '/Users/demo/.npm',
    ])

    expect(review.map((item) => item.path)).toEqual(['/Users/demo/.npm'])
    expect(review[0]?.estimatedCleanupBytes).toBe(200)
    expect(model.ready().scanId).toBe('scan-test')
  })

  it('keeps selection state compact while exposing inherited bounded statuses', () => {
    const leaf = fileNode('/Users/demo/.npm/_cacache/index.json', 200)
    const cache = directory('/Users/demo/.npm/_cacache', [leaf])
    const npm = directory('/Users/demo/.npm', [{ kind: 'dir', dir: cache }])
    const sibling = fileNode('/Users/demo/notes.txt', 50)
    const siblingPath = '/Users/demo/notes.txt'
    const leafPath = '/Users/demo/.npm/_cacache/index.json'
    const model = new PreparedResultModel(
      scanWithRoot(
        directory('/Users/demo', [{ kind: 'dir', dir: npm }, sibling]),
      ),
      systemInfo,
      { staleDays: 90, largeMb: 100 },
    )

    const selection = includeResultPath(
      emptyResultSelection(),
      '/Users/demo/.npm',
    )
    const view = model.selectionView(selection, [
      siblingPath,
      leafPath,
      npm.path,
      cache.path,
    ])

    expect(view.summary).toEqual({
      selectedCount: 1,
      estimatedCleanupBytes: 200,
      folderCount: 1,
    })
    expect(view.statuses).toEqual([
      {
        path: siblingPath,
        state: 'unselected',
        includedByPath: null,
        includedByName: null,
      },
      {
        path: leafPath,
        state: 'included',
        includedByPath: npm.path,
        includedByName: '.npm',
      },
      {
        path: npm.path,
        state: 'selected',
        includedByPath: null,
        includedByName: null,
      },
      {
        path: cache.path,
        state: 'included',
        includedByPath: npm.path,
        includedByName: '.npm',
      },
    ])
    expect(model.reviewSelectionChunk(selection, 0).items).toHaveLength(1)
  })

  it('reports per-path statuses without a summary, including mixed folders', () => {
    const leafPath = '/Users/demo/.npm/_cacache/index.json'
    const siblingPath = '/Users/demo/notes.txt'
    const leaf = fileNode(leafPath, 200)
    const cache = directory('/Users/demo/.npm/_cacache', [leaf])
    const npm = directory('/Users/demo/.npm', [{ kind: 'dir', dir: cache }])
    const sibling = fileNode(siblingPath, 50)
    const model = new PreparedResultModel(
      scanWithRoot(
        directory('/Users/demo', [{ kind: 'dir', dir: npm }, sibling]),
      ),
      systemInfo,
      { staleDays: 90, largeMb: 100 },
    )
    const selection = includeResultPath(emptyResultSelection(), leafPath)

    expect(
      model.treeSelectionStatuses(selection, [
        '/Users/demo',
        npm.path,
        cache.path,
        leafPath,
        siblingPath,
        '/Users/demo/unknown.bin',
      ]),
    ).toEqual([
      {
        path: '/Users/demo',
        state: 'mixed',
        includedByPath: null,
        includedByName: null,
      },
      {
        path: npm.path,
        state: 'mixed',
        includedByPath: null,
        includedByName: null,
      },
      {
        path: cache.path,
        state: 'mixed',
        includedByPath: null,
        includedByName: null,
      },
      {
        path: leafPath,
        state: 'selected',
        includedByPath: null,
        includedByName: null,
      },
      {
        path: siblingPath,
        state: 'unselected',
        includedByPath: null,
        includedByName: null,
      },
      {
        path: '/Users/demo/unknown.bin',
        state: 'unselected',
        includedByPath: null,
        includedByName: null,
      },
    ])
  })

  it('does not send synthetic treemap aggregates to selection status queries', () => {
    expect(
      resultSelectionStatusPaths(
        [{ path: '/volume/item-1.bin' }],
        [
          {
            path: '/volume\u0000detail-threshold',
            kind: 'aggregate',
          },
          { path: '/volume/folder', kind: 'dir' },
        ],
      ),
    ).toEqual(['/volume/item-1.bin', '/volume/folder'])
  })

  it('filters synthetic medium-detail treemap cells from selection status paths', () => {
    const model = new PreparedResultModel(
      largeFlatScan(CLEANUP_REVIEW_BATCH_SIZE * 2),
      systemInfo,
      { staleDays: 90, largeMb: 100 },
    )
    const treemap = model.treemap('/volume', 'medium')
    const paths = resultSelectionStatusPaths(
      model.page('all', 0).rows,
      treemap.cells,
    )

    expect(treemap.cells.some((cell) => cell.kind === 'aggregate')).toBe(true)
    expect(paths.some((path) => path.includes('\u0000'))).toBe(false)
  })

  it('freezes matching filters and lets an explicit exclusion remove a root', () => {
    const cache = directory('/Users/demo/.npm', [
      fileNode('/Users/demo/.npm/cache.bin', 200),
    ])
    const report = fileNode('/Users/demo/report.txt', 50)
    const cachePath = '/Users/demo/.npm'
    const reportPath = '/Users/demo/report.txt'
    const model = new PreparedResultModel(
      scanWithRoot(
        directory('/Users/demo', [{ kind: 'dir', dir: cache }, report]),
      ),
      systemInfo,
      { staleDays: 90, largeMb: 100 },
    )

    const matching = includeMatchingFilter(emptyResultSelection(), 'all')
    const excluded = excludeResultPath(matching, cachePath)
    const view = model.selectionView(excluded, [cachePath, reportPath])

    expect(excluded.matchingFilters).toEqual(['all'])
    expect(view.statuses[0]?.state).toBe('unselected')
    expect(view.statuses[1]?.state).toBe('selected')
    expect(view.summary.selectedCount).toBe(1)
  })

  it('removes a direct root without erasing a nested explicit selection', () => {
    const selection = {
      matchingFilters: [],
      includedPaths: ['/volume/folder', '/volume/folder/item.bin'],
      excludedPaths: [],
    }

    const next = deselectResultPath(selection, '/volume/folder')

    expect(next.includedPaths).toEqual(['/volume/folder/item.bin'])
    expect(next.excludedPaths).toEqual(['/volume/folder'])
  })

  it('clears exclusions when an all-matching filter is selected again', () => {
    const selected = includeMatchingFilter(emptyResultSelection(), 'all')
    const excluded = excludeResultPath(selected, '/volume/folder')

    expect(includeMatchingFilter(excluded, 'all').excludedPaths).toEqual([])
  })

  it('removes a matching filter cleanly while preserving unrelated clauses', () => {
    const safeOnly = excludeResultPath(
      includeMatchingFilter(emptyResultSelection(), 'safe'),
      '/Users/demo/.npm/item-0',
    )
    expect(removeMatchingFilter(safeOnly, 'safe')).toEqual(
      emptyResultSelection(),
    )

    const combined = includeResultPath(
      includeMatchingFilter(
        includeMatchingFilter(emptyResultSelection(), 'safe'),
        'stale',
      ),
      '/Users/demo/Movies/clip.mov',
    )
    const afterSafeRemoved = removeMatchingFilter(combined, 'safe', false, [
      '/Users/demo/.npm/item-0',
    ])
    expect(afterSafeRemoved.matchingFilters).toEqual(['stale'])
    expect(afterSafeRemoved.includedPaths).toEqual([
      '/Users/demo/Movies/clip.mov',
    ])
  })

  it('keeps safe-to-clean items selected across later pages and honors single-row exclusions', () => {
    const safeFiles: TreeNode[] = Array.from({ length: 120 }, (_, index) =>
      fileNode(
        `/Users/demo/.npm/_cacache/item-${String(index).padStart(3, '0')}.tgz`,
        (200 - index) * 1024,
      ),
    )
    const cacheDir = directory('/Users/demo/.npm/_cacache', safeFiles)
    const npmDir = directory('/Users/demo/.npm', [
      { kind: 'dir', dir: cacheDir },
    ])
    const model = new PreparedResultModel(
      scanWithRoot(directory('/Users/demo', [{ kind: 'dir', dir: npmDir }])),
      systemInfo,
      { staleDays: 90, largeMb: 100 },
    )

    const secondPage = model.page('safe', 1)
    expect(secondPage.rows.length).toBeGreaterThan(0)
    const secondPagePaths = secondPage.rows.map((row) => row.path)

    const allSafe = includeMatchingFilter(emptyResultSelection(), 'safe')
    const statuses = model.treeSelectionStatuses(allSafe, secondPagePaths)
    expect(
      statuses.every(
        (status) => status.state === 'selected' || status.state === 'included',
      ),
    ).toBe(true)

    const firstPageTwoPath = secondPagePaths[0]
    if (firstPageTwoPath === undefined) {
      throw new Error('Expected at least one safe item on page two.')
    }
    const withoutOne = deselectResultPath(allSafe, firstPageTwoPath)
    const afterDeselect = model.treeSelectionStatuses(
      withoutOne,
      secondPagePaths,
    )
    expect(afterDeselect[0]?.state).toBe('unselected')
    expect(
      afterDeselect
        .slice(1)
        .every(
          (status) =>
            status.state === 'selected' || status.state === 'included',
        ),
    ).toBe(true)
  })

  it('reviews every selected root through bounded chunks', () => {
    const model = new PreparedResultModel(
      largeFlatScan(CLEANUP_REVIEW_BATCH_SIZE + 1),
      systemInfo,
      { staleDays: 90, largeMb: 100 },
    )
    const paths = Array.from(
      { length: CLEANUP_REVIEW_BATCH_SIZE + 1 },
      (_, index) => `/volume/item-${index}.bin`,
    )
    const selection = {
      matchingFilters: [],
      includedPaths: paths,
      excludedPaths: [],
    }

    const first = model.reviewSelectionChunk(selection, 0)
    const second = model.reviewSelectionChunk(selection, first.nextOffset ?? 0)

    expect(first.items).toHaveLength(CLEANUP_REVIEW_BATCH_SIZE)
    expect(first.nextOffset).toBe(CLEANUP_REVIEW_BATCH_SIZE)
    expect(first.total).toBe(CLEANUP_REVIEW_BATCH_SIZE + 1)
    expect(second.items).toHaveLength(1)
    expect(second.nextOffset).toBeNull()
    expect(first.items.length + second.items.length).toBe(
      CLEANUP_REVIEW_BATCH_SIZE + 1,
    )
  })

  it('keeps Review-first items in a Trash review selection', () => {
    const report = fileNode('/Users/demo/Projects/report.txt', 200)
    const projects = directory('/Users/demo/Projects', [report])
    const model = new PreparedResultModel(
      scanWithRoot(directory('/Users/demo', [{ kind: 'dir', dir: projects }])),
      systemInfo,
      { staleDays: 90, largeMb: 100 },
    )

    const review = model.review(['/Users/demo/Projects/report.txt'])

    expect(review).toHaveLength(1)
    expect(review[0]?.receipt.verdict).toBe('review')
  })

  it('keeps sibling hardlink cleanup estimates local and conservative', () => {
    const cache = directory('/Users/demo/.npm', [
      fileNode('/Users/demo/.npm/first.bin', 100),
      fileNode('/Users/demo/.npm/duplicate.bin', 100, false),
    ])
    const model = new PreparedResultModel(
      scanWithRoot(directory('/Users/demo', [{ kind: 'dir', dir: cache }])),
      systemInfo,
      { staleDays: 90, largeMb: 100 },
    )

    const batch = model.reviewChunk(
      ['/Users/demo/.npm/first.bin', '/Users/demo/.npm/duplicate.bin'],
      0,
    )

    expect(
      Object.fromEntries(
        model
          .page('all', 0)
          .rows.filter((row) => row.path.startsWith('/Users/demo/.npm/'))
          .map((row) => [row.path, row.estimatedCleanupBytes]),
      ),
    ).toEqual({
      '/Users/demo/.npm/duplicate.bin': 0,
      '/Users/demo/.npm/first.bin': 100,
    })
    expect(batch.total).toBe(2)
    expect(batch.estimatedBytes).toBe(100)
    expect(batch.items.map((item) => item.estimatedCleanupBytes)).toEqual([
      100, 0,
    ])
  })

  it('does not subtract duplicate bytes from unrelated directories', () => {
    const npm = directory('/Users/demo/.npm', [
      fileNode('/Users/demo/.npm/index.json', 200),
    ])
    const pip = directory('/Users/demo/Library/Caches/pip', [
      fileNode('/Users/demo/Library/Caches/pip/first.whl', 500),
      fileNode('/Users/demo/Library/Caches/pip/duplicate.whl', 500, false),
    ])
    const caches = directory('/Users/demo/Library/Caches', [
      { kind: 'dir', dir: pip },
    ])
    const library = directory('/Users/demo/Library', [
      { kind: 'dir', dir: caches },
    ])
    const model = new PreparedResultModel(
      scanWithRoot(
        directory('/Users/demo', [
          { kind: 'dir', dir: npm },
          { kind: 'dir', dir: library },
        ]),
      ),
      systemInfo,
      { staleDays: 90, largeMb: 100 },
    )

    const batch = model.reviewChunk(
      ['/Users/demo/.npm', '/Users/demo/Library/Caches/pip'],
      0,
    )

    expect(batch.estimatedBytes).toBe(700)
    expect(
      Object.fromEntries(
        batch.items.map((item) => [item.path, item.estimatedCleanupBytes]),
      ),
    ).toEqual({
      '/Users/demo/.npm': 200,
      '/Users/demo/Library/Caches/pip': 500,
    })
  })

  it('requires explicit chunks instead of truncating large cleanup reviews', () => {
    const children = Array.from(
      { length: CLEANUP_REVIEW_BATCH_SIZE + 1 },
      (_, index) => fileNode(`/Users/demo/.npm/item-${index}`, 1),
    )
    const npm = directory('/Users/demo/.npm', children)
    const model = new PreparedResultModel(
      scanWithRoot(directory('/Users/demo', [{ kind: 'dir', dir: npm }])),
      systemInfo,
      { staleDays: 90, largeMb: 100 },
    )
    const paths = children.map((child) =>
      child.kind === 'file' ? child.file.path : child.dir.path,
    )

    expect(() => model.review(paths)).toThrow(/request batches/)
    const first = model.reviewChunk(paths, 0)
    const second = model.reviewChunk(paths, first.nextOffset ?? 0)
    expect(first.items).toHaveLength(CLEANUP_REVIEW_BATCH_SIZE)
    expect(first.nextOffset).toBe(CLEANUP_REVIEW_BATCH_SIZE)
    expect(first.total).toBe(CLEANUP_REVIEW_BATCH_SIZE + 1)
    expect(second.items).toHaveLength(1)
    expect(second.nextOffset).toBeNull()
  })
})

describe('result worker protocol', () => {
  it('rejects unknown operations, malformed request IDs, and invalid pages', () => {
    const unknownOperation = {
      type: 'request',
      requestId: 1,
      operation: 'unknown',
    }
    expect(() => decodeResultWorkerCommand(unknownOperation)).toThrow()
    expect(
      Option.getOrUndefined(
        decodeResultWorkerRequestIdentity(unknownOperation),
      ),
    ).toEqual({ requestId: 1 })
    expect(() =>
      decodeResultWorkerCommand({
        type: 'request',
        requestId: 1.5,
        operation: 'receipt',
        path: '/tmp/item',
      }),
    ).toThrow()
    expect(() =>
      decodeResultWorkerCommand({
        type: 'request',
        requestId: 1,
        operation: 'page',
        filter: 'all',
        pageIndex: Number.NaN,
      }),
    ).toThrow()
  })

  it('rejects malformed and unknown response envelopes', () => {
    expect(() =>
      decodeResultWorkerResponse({
        type: 'response',
        requestId: 1,
        operation: 'unknown',
        value: null,
      }),
    ).toThrow()
    expect(() =>
      decodeResultWorkerResponse({
        type: 'failure',
        requestId: Number.NaN,
        message: 'worker failed',
      }),
    ).toThrow()
    expect(
      decodeResultWorkerResponse({
        type: 'failure',
        requestId: 2,
        message: 'worker failed',
      }),
    ).toEqual({
      type: 'failure',
      requestId: 2,
      message: 'worker failed',
    })
  })

  it('decodes bounded selection commands and inherited response states', () => {
    const selection = {
      matchingFilters: ['safe'],
      includedPaths: ['/Users/demo/.cache'],
      excludedPaths: [],
    }
    expect(
      decodeResultWorkerCommand({
        type: 'request',
        requestId: 3,
        operation: 'selectionView',
        selection,
        paths: ['/Users/demo/.cache/item'],
      }),
    ).toEqual({
      type: 'request',
      requestId: 3,
      operation: 'selectionView',
      selection,
      paths: ['/Users/demo/.cache/item'],
    })
    expect(
      decodeResultWorkerCommand({
        type: 'request',
        requestId: 4,
        operation: 'reviewSelectionChunk',
        selection,
        offset: 100,
      }),
    ).toMatchObject({ operation: 'reviewSelectionChunk', offset: 100 })
    expect(
      decodeResultWorkerCommand({
        type: 'request',
        requestId: 5,
        operation: 'treeWindow',
        query: {
          filter: 'all',
          expandedPaths: ['/Users/demo'],
          pageIndex: 0,
          selection,
          revealPath: '/Users/demo/.cache/item',
        },
      }),
    ).toMatchObject({
      operation: 'treeWindow',
      query: { filter: 'all', pageIndex: 0 },
    })
    expect(
      decodeResultSelectionView({
        summary: {
          selectedCount: 1,
          estimatedCleanupBytes: 200,
          folderCount: 1,
        },
        statuses: [
          {
            path: '/Users/demo/.cache/item',
            state: 'included',
            includedByPath: '/Users/demo/.cache',
            includedByName: '.cache',
          },
        ],
      }),
    ).toEqual({
      summary: {
        selectedCount: 1,
        estimatedCleanupBytes: 200,
        folderCount: 1,
      },
      statuses: [
        {
          path: '/Users/demo/.cache/item',
          state: 'included',
          includedByPath: '/Users/demo/.cache',
          includedByName: '.cache',
        },
      ],
    })
  })

  it('projects an expanded tree in stable parent-first order with bounded pages', () => {
    const nested = directory('/volume/folder', [
      fileNode('/volume/folder/large.bin', 200),
      fileNode('/volume/folder/small.bin', 20),
    ])
    const model = new PreparedResultModel(
      scanWithRoot(
        directory('/volume', [
          fileNode('/volume/root.bin', 300),
          { kind: 'dir', dir: nested },
          fileNode('/volume/tiny.bin', 1),
        ]),
      ),
      systemInfo,
      { staleDays: 90, largeMb: 100 },
    )

    const window = model.treeWindow({
      filter: 'all',
      expandedPaths: ['/volume', '/volume/folder'],
      pageIndex: 0,
      selection: emptyResultSelection(),
    })

    expect(window.root.path).toBe('/volume')
    expect(window.expandedPaths).toEqual(['/volume/folder'])
    expect(window.rows.map((row) => row.path)).toEqual([
      '/volume/root.bin',
      '/volume/folder',
      '/volume/folder/large.bin',
      '/volume/folder/small.bin',
      '/volume/tiny.bin',
    ])
    expect(window.rows.map((row) => row.depth)).toEqual([1, 1, 2, 2, 1])
    expect(window.total).toBe(5)
    expect(window.from).toBe(1)
    expect(window.to).toBe(5)
    expect(
      model.treeWindow({
        filter: 'all',
        expandedPaths: ['/volume/folder'],
        pageIndex: 999,
        selection: emptyResultSelection(),
      }).pageIndex,
    ).toBe(0)
    expect(compareResultTreeSiblingNames('z', 'é')).toBeLessThan(0)
  })

  it('keeps filtered context ancestors visible without making them selectable', () => {
    const nested = directory('/volume/context', [
      fileNode('/volume/context/old.bin', 20),
    ])
    const model = new PreparedResultModel(
      scanWithRoot(directory('/volume', [{ kind: 'dir', dir: nested }])),
      systemInfo,
      { staleDays: 90, largeMb: 100 },
    )

    const window = model.treeWindow({
      filter: 'stale',
      expandedPaths: ['/volume', '/volume/context'],
      pageIndex: 0,
      selection: emptyResultSelection(),
    })
    const context = window.rows.find((row) => row.path === '/volume/context')
    const oldFile = window.rows.find(
      (row) => row.path === '/volume/context/old.bin',
    )

    expect(context).toMatchObject({
      contextOnly: true,
      selectable: false,
      selectionState: 'unselected',
    })
    expect(oldFile).toMatchObject({
      contextOnly: false,
      selectable: true,
      selectionState: 'unselected',
    })
  })

  it('reports mixed selection state from descendants outside the current page', () => {
    const children = Array.from({ length: 101 }, (_, index) =>
      fileNode(`/volume/folder/item-${index}.bin`, index + 1),
    )
    const folder = directory('/volume/folder', children)
    const model = new PreparedResultModel(
      scanWithRoot(directory('/volume', [{ kind: 'dir', dir: folder }])),
      systemInfo,
      { staleDays: 90, largeMb: 100 },
    )
    const selectedPath = '/volume/folder/item-0.bin'
    const selection = includeResultPath(emptyResultSelection(), selectedPath)

    const first = model.treeWindow({
      filter: 'all',
      expandedPaths: ['/volume/folder'],
      pageIndex: 0,
      selection,
    })
    const second = model.treeWindow({
      filter: 'all',
      expandedPaths: ['/volume/folder'],
      pageIndex: 1,
      selection,
    })
    const folderRow = first.rows.find((row) => row.path === '/volume/folder')
    const selectedRow = second.rows.find((row) => row.path === selectedPath)

    expect(folderRow?.selectionState).toBe('mixed')
    expect(selectedRow).toMatchObject({
      selectionState: 'selected',
      selectable: true,
    })
    expect(first.root.selectionState).toBe('mixed')
    expect(second.total).toBe(102)
  })

  it('exposes folded children as omissions instead of fabricating rows', () => {
    const folded = directory('/volume/folded', [
      fileNode('/volume/folded/known.bin', 10),
    ])
    folded.logicalBytes += 30
    folded.foldedFiles = 2
    folded.foldedBytes = 30
    const root = directory('/volume', [{ kind: 'dir', dir: folded }])
    root.foldedFiles = folded.foldedFiles
    root.foldedBytes = folded.foldedBytes
    const model = new PreparedResultModel(scanWithRoot(root), systemInfo, {
      staleDays: 90,
      largeMb: 100,
    })

    const window = model.treeWindow({
      filter: 'all',
      expandedPaths: ['/volume/folded'],
      pageIndex: 0,
      selection: emptyResultSelection(),
    })
    const row = window.rows.find((item) => item.path === '/volume/folded')

    expect(row).toMatchObject({
      hasChildren: true,
      childrenComplete: false,
      omittedChildrenCount: 2,
      omittedChildrenBytes: 30,
      omissionReason: 'folded',
    })
    expect(window.rows.map((item) => item.path)).not.toContain(
      '/volume/folded/folded-files',
    )
  })

  it('fails closed for invalid paths and cancelled tree selection', () => {
    const model = new PreparedResultModel(largeFlatScan(2), systemInfo, {
      staleDays: 90,
      largeMb: 100,
    })

    expect(() =>
      model.treeWindow({
        filter: 'all',
        expandedPaths: ['/outside'],
        pageIndex: 0,
        selection: emptyResultSelection(),
      }),
    ).toThrow(/outside the scanned result/)
    const window = model.treeWindow({
      filter: 'all',
      expandedPaths: ['/volume'],
      pageIndex: 0,
      selection: includeResultPath(
        emptyResultSelection(),
        '/volume/item-0.bin',
      ),
    })
    expect(window.rows[0]).toMatchObject({
      deletionAuthorized: false,
      selectable: false,
      selectionState: 'unselected',
    })
  })

  it('accounts duplicate notable bytes only through unique parent rollups', () => {
    const first = directory('/volume/first', [
      fileNode('/volume/first/original.bin', 100),
    ])
    const duplicate = directory('/volume/duplicate', [
      fileNode('/volume/duplicate/alias.bin', 700, false),
    ])
    const model = new PreparedResultModel(
      scanWithRoot(
        directory('/volume', [
          { kind: 'dir', dir: first },
          { kind: 'dir', dir: duplicate },
        ]),
      ),
      systemInfo,
      { staleDays: 90, largeMb: 100 },
    )

    const window = model.treeWindow({
      filter: 'all',
      expandedPaths: ['/volume/first', '/volume/duplicate'],
      pageIndex: 0,
      selection: emptyResultSelection(),
    })
    const duplicateRow = window.rows.find(
      (row) => row.path === '/volume/duplicate/alias.bin',
    )
    const duplicateDirectory = window.rows.find(
      (row) => row.path === '/volume/duplicate',
    )

    expect(window.root.logicalBytes).toBe(100)
    expect(window.root.childrenComplete).toBe(true)
    expect(duplicateDirectory).toMatchObject({
      logicalBytes: 0,
      childrenComplete: true,
    })
    expect(duplicateRow).toMatchObject({
      logicalBytes: 700,
      duplicateLink: true,
      countsTowardUnique: false,
      childrenComplete: true,
    })
  })

  it('uses the root logical total for web root-child percentages', () => {
    const folder = directory('/volume/folder', [
      fileNode('/volume/folder/large.bin', 200),
      fileNode('/volume/folder/small.bin', 20),
    ])
    const model = new PreparedResultModel(
      scanWithRoot(
        directory('/volume', [
          fileNode('/volume/root.bin', 300),
          { kind: 'dir', dir: folder },
          fileNode('/volume/tiny.bin', 1),
        ]),
      ),
      systemInfo,
      { staleDays: 90, largeMb: 100 },
    )

    const window = model.treeWindow({
      filter: 'all',
      expandedPaths: ['/volume/folder'],
      pageIndex: 0,
      selection: emptyResultSelection(),
    })
    const rootFile = window.rows.find((row) => row.path === '/volume/root.bin')
    const folderRow = window.rows.find((row) => row.path === '/volume/folder')

    expect(rootFile?.percentOfParent).toBeCloseTo((300 / 521) * 100)
    expect(folderRow?.percentOfParent).toBeCloseTo((220 / 521) * 100)
  })

  it('never promotes a parent folder as a cleanup root when a descendant is excluded', () => {
    const keepPath = '/Users/demo/.npm/keep.txt'
    const trashPath = '/Users/demo/.npm/trash.bin'
    const npm = directory('/Users/demo/.npm', [
      fileNode(keepPath, 100),
      fileNode(trashPath, 200),
    ])
    const model = new PreparedResultModel(
      scanWithRoot(directory('/Users/demo', [{ kind: 'dir', dir: npm }])),
      systemInfo,
      { staleDays: 90, largeMb: 100 },
    )

    const filterSelection = excludeResultPath(
      includeMatchingFilter(emptyResultSelection(), 'all'),
      keepPath,
    )
    const filterBatch = model.reviewSelectionChunk(filterSelection, 0)
    expect(filterBatch.items.map((item) => item.path)).toEqual([trashPath])

    const explicitConflict = {
      matchingFilters: [],
      includedPaths: [npm.path],
      excludedPaths: [keepPath],
    }
    const conflictBatch = model.reviewSelectionChunk(explicitConflict, 0)
    expect(conflictBatch.items.map((item) => item.path)).toEqual([trashPath])
    expect(
      model.treeSelectionStatuses(explicitConflict, [
        npm.path,
        trashPath,
        keepPath,
      ]),
    ).toEqual([
      {
        path: npm.path,
        state: 'mixed',
        includedByPath: null,
        includedByName: null,
      },
      {
        path: trashPath,
        state: 'selected',
        includedByPath: null,
        includedByName: null,
      },
      {
        path: keepPath,
        state: 'unselected',
        includedByPath: null,
        includedByName: null,
      },
    ])
  })

  it('reports hasReviewItems when a safe folder contains a review-first descendant', () => {
    const syncedChild = fileNode('/Users/demo/.npm/OneDrive/important.bin', 100)
    const oneDrive = directory('/Users/demo/.npm/OneDrive', [syncedChild])
    const npm = directory('/Users/demo/.npm', [{ kind: 'dir', dir: oneDrive }])
    const model = new PreparedResultModel(
      scanWithRoot(directory('/Users/demo', [{ kind: 'dir', dir: npm }])),
      systemInfo,
      { staleDays: 90, largeMb: 100 },
    )

    const batch = model.reviewSelectionChunk(
      includeResultPath(emptyResultSelection(), npm.path),
      0,
    )
    expect(batch.items.map((item) => item.path)).toEqual([npm.path])
    expect(batch.items[0]?.receipt.verdict).toBe('safe')
    expect(batch.hasReviewItems).toBe(true)
    expect(batch.permanentAllowed).toBe(false)
  })

  it('blocks protected personal folders and protected-containing ancestors from selection', () => {
    const docFile = fileNode('/Users/demo/Documents/tax.pdf', 2_000_000)
    const docsDir = directory('/Users/demo/Documents', [docFile])
    const sshKey = fileNode('/Users/demo/.ssh/id_ed25519', 4_096)
    const sshDir = directory('/Users/demo/.ssh', [sshKey])
    const keychains = directory('/Users/demo/Library/Keychains', [
      fileNode('/Users/demo/Library/Keychains/login.keychain-db', 64_000),
    ])
    const npmCache = directory('/Users/demo/.npm', [
      fileNode('/Users/demo/.npm/index.json', 10_000),
    ])
    const libraryDir = directory('/Users/demo/Library', [
      { kind: 'dir', dir: keychains },
    ])
    const model = new PreparedResultModel(
      scanWithRoot(
        directory('/Users/demo', [
          { kind: 'dir', dir: docsDir },
          { kind: 'dir', dir: sshDir },
          { kind: 'dir', dir: libraryDir },
          { kind: 'dir', dir: npmCache },
        ]),
      ),
      systemInfo,
      { staleDays: 90, largeMb: 100 },
    )

    expect(model.receipt(docsDir.path)?.deletionAuthorized).toBe(false)
    expect(
      model.receipt('/Users/demo/Documents/tax.pdf')?.deletionAuthorized,
    ).toBe(false)
    expect(model.receipt(sshDir.path)?.deletionAuthorized).toBe(false)
    expect(
      model.receipt('/Users/demo/.ssh/id_ed25519')?.deletionAuthorized,
    ).toBe(false)
    expect(model.receipt(libraryDir.path)?.deletionAuthorized).toBe(false)
    expect(model.receipt(keychains.path)?.deletionAuthorized).toBe(false)
    expect(model.receipt(npmCache.path)?.deletionAuthorized).toBe(true)

    const allSelected = model.reviewSelectionChunk(
      includeMatchingFilter(emptyResultSelection(), 'all'),
      0,
    )
    expect(allSelected.items.map((item) => item.path)).toEqual([npmCache.path])
    expect(allSelected.permanentAllowed).toBe(true)
  })

  it('keeps heuristic-safe uncategorized items Trash-only while allowing catalog-safe permanent cleanup', () => {
    const oldEpoch = systemInfo.nowEpochSecs - 45 * 86_400
    const heuristicFile: TreeNode = {
      kind: 'file',
      file: {
        path: '/Users/demo/Library/Caches/UnknownTool/old.tmp',
        logicalBytes: 60 * 1024 * 1024,
        allocatedBytes: 60 * 1024 * 1024,
        modifiedTime: oldEpoch,
        isSymlink: false,
        duplicateLink: false,
        countsTowardUnique: true,
      },
    }
    const unknownTool = directory('/Users/demo/Library/Caches/UnknownTool', [
      heuristicFile,
    ])
    const caches = directory('/Users/demo/Library/Caches', [
      { kind: 'dir', dir: unknownTool },
    ])
    const library = directory('/Users/demo/Library', [
      { kind: 'dir', dir: caches },
    ])
    const npmFile: TreeNode = {
      kind: 'file',
      file: {
        path: '/Users/demo/.npm/_cacache/index.json',
        logicalBytes: 2 * 1024 * 1024,
        allocatedBytes: 2 * 1024 * 1024,
        modifiedTime: oldEpoch,
        isSymlink: false,
        duplicateLink: false,
        countsTowardUnique: true,
      },
    }
    const npmCache = directory('/Users/demo/.npm/_cacache', [npmFile])
    const npm = directory('/Users/demo/.npm', [{ kind: 'dir', dir: npmCache }])

    const model = new PreparedResultModel(
      scanWithRoot(
        directory('/Users/demo', [
          { kind: 'dir', dir: library },
          { kind: 'dir', dir: npm },
        ]),
      ),
      systemInfo,
      { staleDays: 30, largeMb: 50 },
    )

    const heuristicReceipt = model.receipt(heuristicFile.file.path)
    expect(heuristicReceipt?.receipt.verdict).toBe('safe')
    expect(heuristicReceipt?.categoryLabel).toBeNull()

    const heuristicBatch = model.reviewSelectionChunk(
      includeResultPath(emptyResultSelection(), heuristicFile.file.path),
      0,
    )
    expect(heuristicBatch.hasReviewItems).toBe(false)
    expect(heuristicBatch.permanentAllowed).toBe(false)

    const catalogBatch = model.reviewSelectionChunk(
      includeResultPath(emptyResultSelection(), npmFile.file.path),
      0,
    )
    expect(catalogBatch.hasReviewItems).toBe(false)
    expect(catalogBatch.permanentAllowed).toBe(true)

    const mixedBatch = model.reviewSelectionChunk(
      includeResultPath(
        includeResultPath(emptyResultSelection(), npmFile.file.path),
        heuristicFile.file.path,
      ),
      0,
    )
    expect(mixedBatch.hasReviewItems).toBe(false)
    expect(mixedBatch.permanentAllowed).toBe(false)
  })

  it('summarizes review categories across the entire selection beyond chunk 0', () => {
    const npmFiles: TreeNode[] = Array.from({ length: 105 }, (_, index) =>
      fileNode(
        `/Users/demo/.npm/_cacache/pkg-${String(index).padStart(3, '0')}.tgz`,
        8_192,
      ),
    )
    const pipFiles: TreeNode[] = Array.from({ length: 3 }, (_, index) =>
      fileNode(`/Users/demo/Library/Caches/pip/wheel-${index}.whl`, 2_048),
    )
    const npmDir = directory('/Users/demo/.npm', [
      { kind: 'dir', dir: directory('/Users/demo/.npm/_cacache', npmFiles) },
    ])
    const pipDir = directory('/Users/demo/Library', [
      {
        kind: 'dir',
        dir: directory('/Users/demo/Library/Caches', [
          {
            kind: 'dir',
            dir: directory('/Users/demo/Library/Caches/pip', pipFiles),
          },
        ]),
      },
    ])
    const model = new PreparedResultModel(
      scanWithRoot(
        directory('/Users/demo', [
          { kind: 'dir', dir: npmDir },
          { kind: 'dir', dir: pipDir },
        ]),
      ),
      systemInfo,
      { staleDays: 90, largeMb: 100 },
    )

    const selection = {
      matchingFilters: [],
      includedPaths: [
        ...npmFiles.map((node) => (node.kind === 'file' ? node.file.path : '')),
        ...pipFiles.map((node) => (node.kind === 'file' ? node.file.path : '')),
      ],
      excludedPaths: [],
    }
    const chunk0 = model.reviewSelectionChunk(selection, 0)
    expect(chunk0.total).toBe(108)
    expect(chunk0.items).toHaveLength(100)
    expect(chunk0.nextOffset).toBe(100)
    expect(chunk0.categories).toEqual([
      {
        label: 'npm cache',
        isCategorized: true,
        verdict: 'safe',
        count: 105,
        estimatedBytes: 105 * 8_192,
      },
      {
        label: 'pip cache',
        isCategorized: true,
        verdict: 'safe',
        count: 3,
        estimatedBytes: 3 * 2_048,
      },
    ])
  })

  it('clears exclusions when re-including a path or deselecting the last path', () => {
    const selected = includeResultPath(emptyResultSelection(), '/volume/a')
    expect(deselectResultPath(selected, '/volume/a')).toEqual(
      emptyResultSelection(),
    )

    const allWithExclude = excludeResultPath(
      includeMatchingFilter(emptyResultSelection(), 'all'),
      '/volume/a',
    )
    expect(
      includeResultPath(allWithExclude, '/volume/a').excludedPaths,
    ).toEqual([])
  })

  it('keeps root selectionState unselected on cancelled scans', () => {
    const model = new PreparedResultModel(largeFlatScan(2), systemInfo, {
      staleDays: 90,
      largeMb: 100,
    })
    const window = model.treeWindow({
      filter: 'all',
      expandedPaths: [],
      pageIndex: 0,
      selection: includeResultPath(
        emptyResultSelection(),
        '/volume/item-0.bin',
      ),
    })
    expect(window.root.selectionState).toBe('unselected')
  })
})
