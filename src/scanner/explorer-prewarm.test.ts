import { describe, expect, it } from 'vitest'
import type {
  ResultSelection,
  ResultTreeRow,
  ResultTreeWindow,
} from '../domain/result-model'
import {
  EXPLORER_PREWARM_FOLDER_LIMIT,
  EXPLORER_PREWARM_HOVER_DELAY_MS,
  EXPLORER_PREWARM_KEY_LIMIT,
  EXPLORER_PREWARM_LOW_END_FOLDER_LIMIT,
  EXPLORER_PREWARM_LOW_END_HOVER_DELAY_MS,
  explorerExpansionPrewarmQuery,
  explorerInitialPrewarmPlan,
  explorerPrewarmBudget,
  explorerPrewarmKey,
  explorerWindowQuery,
} from './explorer-prewarm'

const selection: ResultSelection = {
  matchingFilters: [],
  includedPaths: [],
  excludedPaths: [],
}

function row(overrides: Partial<ResultTreeRow> = {}): ResultTreeRow {
  return {
    path: '/Users/demo/folder',
    parentPath: '/Users/demo',
    name: 'folder',
    kind: 'dir',
    depth: 1,
    logicalBytes: 1024,
    allocatedBytes: 1024,
    allocatedKnown: true,
    modifiedTime: null,
    visible: true,
    deletionAuthorized: true,
    selectable: true,
    contextOnly: false,
    selectionState: 'unselected',
    includedByPath: null,
    includedByName: null,
    estimatedCleanupBytes: 512,
    verdict: 'safe',
    large: false,
    stale: false,
    reason: 'Cache data can be rebuilt.',
    hasChildren: true,
    childrenComplete: true,
    omittedChildrenCount: null,
    omittedChildrenBytes: null,
    omissionReason: null,
    directoryComplete: true,
    estimated: false,
    unknownGaps: 0,
    notableFiles: 1,
    directories: 0,
    foldedFiles: 0,
    foldedBytes: 0,
    percentOfParent: null,
    isSymlink: false,
    duplicateLink: false,
    countsTowardUnique: true,
    ...overrides,
  }
}

function window(overrides: Partial<ResultTreeWindow> = {}): ResultTreeWindow {
  return {
    root: row({
      path: '/Users/demo',
      name: 'demo',
      parentPath: null,
      depth: 0,
    }),
    rows: [],
    filter: 'all',
    expandedPaths: ['/Users/demo'],
    pageIndex: 0,
    pageCount: 3,
    from: 1,
    to: 0,
    total: 250,
    reveal: null,
    ...overrides,
  }
}

describe('explorer prewarm planning', () => {
  it('warms both neighboring pages inside the page bounds', () => {
    const middle = explorerInitialPrewarmPlan(
      window({ pageIndex: 1, pageCount: 3 }),
      selection,
    )
    expect(middle.windowQueries.map((query) => query.pageIndex)).toEqual([0, 2])

    const first = explorerInitialPrewarmPlan(window(), selection)
    expect(first.windowQueries.map((query) => query.pageIndex)).toEqual([1])

    const single = explorerInitialPrewarmPlan(
      window({ pageIndex: 0, pageCount: 1 }),
      selection,
    )
    expect(single.windowQueries).toEqual([])
  })

  it('warms only a bounded prefix of the largest visible folders', () => {
    const rows = [
      row({ path: '/Users/demo/big', name: 'big' }),
      row({ path: '/Users/demo/second', name: 'second' }),
      row({ path: '/Users/demo/leaf', name: 'leaf', kind: 'file' }),
      row({ path: '/Users/demo/empty', name: 'empty', hasChildren: false }),
      row({ path: '/Users/demo/third', name: 'third' }),
      row({ path: '/Users/demo/fourth', name: 'fourth' }),
      row({ path: '/Users/demo/fifth', name: 'fifth' }),
    ]
    const plan = explorerInitialPrewarmPlan(window({ rows }), selection)

    expect(plan.childrenQueries).toHaveLength(EXPLORER_PREWARM_FOLDER_LIMIT)
    expect(plan.childrenQueries.map((query) => query.parentPath)).toEqual([
      '/Users/demo/big',
      '/Users/demo/second',
      '/Users/demo/third',
      '/Users/demo/fourth',
    ])
    expect(plan.childrenQueries.every((query) => query.pageIndex === 0)).toBe(
      true,
    )
  })

  it('builds the expansion query for one collapsed folder and skips expanded ones', () => {
    const current = window({
      expandedPaths: ['/Users/demo', '/Users/demo/b'],
      pageIndex: 2,
    })
    const query = explorerExpansionPrewarmQuery(
      current,
      '/Users/demo/a',
      selection,
    )
    expect(query).not.toBeNull()
    expect(query?.expandedPaths).toEqual([
      '/Users/demo',
      '/Users/demo/a',
      '/Users/demo/b',
    ])
    expect(query?.pageIndex).toBe(2)
    expect(query?.revealPath).toBeNull()

    expect(
      explorerExpansionPrewarmQuery(current, '/Users/demo/b', selection),
    ).toBeNull()
  })

  it('builds window queries that reuse the current layout', () => {
    const current = window({ expandedPaths: ['/Users/demo', '/Users/demo/a'] })
    const query = explorerWindowQuery(current, selection, 1)

    expect(query).toEqual({
      filter: 'all',
      expandedPaths: ['/Users/demo', '/Users/demo/a'],
      pageIndex: 1,
      selection,
      revealPath: null,
    })
  })

  it('keys warm decisions by layout, page, and exact selection', () => {
    const base = explorerPrewarmKey(
      'all',
      ['/Users/demo/b', '/Users/demo/a', '/Users/demo/a'],
      1,
      selection,
    )
    expect(
      explorerPrewarmKey(
        'all',
        ['/Users/demo/a', '/Users/demo/b'],
        1,
        selection,
      ),
    ).toBe(base)

    const included: ResultSelection = {
      ...selection,
      includedPaths: ['/Users/demo/a'],
    }
    expect(explorerPrewarmKey('all', ['/Users/demo/a'], 1, included)).not.toBe(
      base,
    )
    expect(
      explorerPrewarmKey(
        'safe',
        ['/Users/demo/a', '/Users/demo/b'],
        1,
        selection,
      ),
    ).not.toBe(base)
    expect(
      explorerPrewarmKey(
        'all',
        ['/Users/demo/a', '/Users/demo/b'],
        2,
        selection,
      ),
    ).not.toBe(base)
  })

  it('keeps the remembered-decision bound small', () => {
    expect(EXPLORER_PREWARM_KEY_LIMIT).toBeLessThanOrEqual(64)
    expect(EXPLORER_PREWARM_FOLDER_LIMIT).toBeLessThanOrEqual(8)
  })

  it('scales speculative prewarm down on low-core or low-memory hosts', () => {
    const lowCore = explorerPrewarmBudget(4, 16)
    expect(lowCore).toEqual({
      folderLimit: EXPLORER_PREWARM_LOW_END_FOLDER_LIMIT,
      warmNeighborPages: false,
      hoverDelayMs: EXPLORER_PREWARM_LOW_END_HOVER_DELAY_MS,
    })

    const lowMemory = explorerPrewarmBudget(8, 4)
    expect(lowMemory.folderLimit).toBe(EXPLORER_PREWARM_LOW_END_FOLDER_LIMIT)
    expect(lowMemory.warmNeighborPages).toBe(false)

    const highEnd = explorerPrewarmBudget(12, 24)
    expect(highEnd).toEqual({
      folderLimit: EXPLORER_PREWARM_FOLDER_LIMIT,
      warmNeighborPages: true,
      hoverDelayMs: EXPLORER_PREWARM_HOVER_DELAY_MS,
    })

    const constrainedPlan = explorerInitialPrewarmPlan(
      window({
        pageIndex: 1,
        pageCount: 3,
        rows: [
          row({ path: '/Users/demo/big', name: 'big' }),
          row({ path: '/Users/demo/second', name: 'second' }),
        ],
      }),
      selection,
      lowCore.folderLimit,
      lowCore.warmNeighborPages,
    )
    expect(constrainedPlan.windowQueries).toEqual([])
    expect(constrainedPlan.childrenQueries.map((q) => q.parentPath)).toEqual([
      '/Users/demo/big',
    ])
  })
})
