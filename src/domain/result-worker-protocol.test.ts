import { describe, expect, it } from 'vitest'
import { Schema } from 'effect'
import {
  ByteCount,
  decodeCleanupReviewBatch,
  decodeCleanupReviewItems,
  decodeHierarchicalTreemapView,
  decodeResultPage,
  decodeResultReadySnapshot,
  decodeResultTreeChildPage,
  decodeResultTreeReveal,
  decodeResultTreeSelectionStatuses,
  decodeResultTreeSelectionView,
  decodeResultTreeWindow,
  decodeResultWorkerCommand,
  decodeResultWorkerResponse,
  decodeTriageItem,
} from './result-worker-protocol'

describe('native result response decoders', () => {
  it('rejects malformed responses for every native result command', () => {
    expect(() => decodeResultReadySnapshot({})).toThrow()
    expect(() => decodeResultPage({})).toThrow()
    expect(() => decodeTriageItem({})).toThrow()
    expect(() => decodeCleanupReviewItems({})).toThrow()
    expect(() => decodeCleanupReviewBatch({})).toThrow()
    expect(() => decodeHierarchicalTreemapView({})).toThrow()
  })

  it('rejects malformed tree metadata, root rows, and child rows', () => {
    const row = {
      path: '/volume/item.bin',
      parentPath: '/volume',
      name: 'item.bin',
      kind: 'file',
      depth: 1,
      logicalBytes: 10,
      allocatedBytes: 10,
      allocatedKnown: true,
      modifiedTime: 1_600_000_000,
      visible: true,
      deletionAuthorized: true,
      selectable: true,
      contextOnly: false,
      selectionState: 'unselected',
      includedByPath: null,
      includedByName: null,
      estimatedCleanupBytes: 10,
      verdict: 'safe',
      large: false,
      stale: false,
      reason: 'test',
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
    const window = {
      root: {
        ...row,
        path: '/volume',
        parentPath: null,
        name: 'volume',
        kind: 'dir',
      },
      rows: [row],
      filter: 'all',
      expandedPaths: [],
      pageIndex: 0,
      pageCount: 1,
      from: 1,
      to: 1,
      total: 1,
      reveal: null,
    }

    expect(decodeResultTreeWindow(window)).toEqual(window)
    expect(() =>
      decodeResultTreeWindow({
        ...window,
        root: { ...window.root, omissionReason: 'unknown' },
      }),
    ).toThrow()
    expect(() => decodeResultTreeWindow({ ...window, root: {} })).toThrow()
    expect(() => decodeResultTreeWindow({ ...window, rows: [{}] })).toThrow()
    expect(() =>
      decodeResultTreeWindow({
        ...window,
        rows: [{ ...row, percentOfParent: Number.NaN }],
      }),
    ).toThrow()
  })

  it('decodes immutable child pages, reveals, and tree selection statuses', () => {
    const childRow = {
      path: '/volume/item.bin',
      parentPath: '/volume',
      name: 'item.bin',
      kind: 'file',
      depth: 1,
      logicalBytes: 10,
      allocatedBytes: 10,
      allocatedKnown: true,
      modifiedTime: 1_600_000_000,
      visible: true,
      deletionAuthorized: true,
      selectable: true,
      contextOnly: false,
      estimatedCleanupBytes: 10,
      verdict: 'safe',
      large: false,
      stale: false,
      reason: 'test',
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
    const childPage = {
      parentPath: '/volume',
      parent: {
        ...childRow,
        path: '/volume',
        parentPath: null,
        name: 'volume',
        kind: 'dir',
      },
      rows: [childRow],
      filter: 'all',
      pageIndex: 0,
      pageCount: 1,
      from: 1,
      to: 1,
      total: 1,
    }
    expect(decodeResultTreeChildPage(childPage)).toEqual(childPage)
    expect(() =>
      decodeResultTreeChildPage({
        ...childPage,
        rows: [{ ...childRow, logicalBytes: -1 }],
      }),
    ).toThrow()

    const reveal = {
      path: '/volume/item.bin',
      ancestorPaths: ['/volume'],
      relativeIndex: 0,
      visibleIndex: null,
    }
    expect(decodeResultTreeReveal(reveal)).toEqual(reveal)

    const selection = {
      summary: { selectedCount: 1, estimatedCleanupBytes: 10, folderCount: 0 },
      statuses: [
        {
          path: '/volume',
          state: 'mixed',
          includedByPath: null,
          includedByName: null,
        },
      ],
    }
    expect(decodeResultTreeSelectionView(selection)).toEqual(selection)
    expect(() =>
      decodeResultTreeSelectionView({
        ...selection,
        statuses: [{ ...selection.statuses[0], state: 'unknown' }],
      }),
    ).toThrow()

    expect(decodeResultTreeSelectionStatuses(selection.statuses)).toEqual(
      selection.statuses,
    )
    expect(() =>
      decodeResultTreeSelectionStatuses([
        { ...selection.statuses[0], state: 'unknown' },
      ]),
    ).toThrow()
  })

  it('accepts the cached tree worker commands and responses', () => {
    expect(
      decodeResultWorkerCommand({
        type: 'request',
        requestId: 1,
        operation: 'treeChildren',
        query: { parentPath: '/volume', filter: 'all', pageIndex: 0 },
      }),
    ).toBeDefined()
    expect(
      decodeResultWorkerCommand({
        type: 'request',
        requestId: 2,
        operation: 'treeReveal',
        query: { path: '/volume/item.bin', filter: 'all' },
      }),
    ).toBeDefined()
    expect(
      decodeResultWorkerCommand({
        type: 'request',
        requestId: 3,
        operation: 'treeSelection',
        selection: {
          matchingFilters: [],
          includedPaths: ['/volume/item.bin'],
          excludedPaths: [],
        },
        paths: ['/volume'],
      }),
    ).toBeDefined()
    expect(
      decodeResultWorkerCommand({
        type: 'request',
        requestId: 4,
        operation: 'treeSelectionStatuses',
        selection: {
          matchingFilters: [],
          includedPaths: ['/volume/item.bin'],
          excludedPaths: [],
        },
        paths: ['/volume'],
      }),
    ).toBeDefined()
    expect(() =>
      decodeResultWorkerCommand({
        type: 'request',
        requestId: 5,
        operation: 'treeChildren',
        query: { parentPath: '/volume', filter: 'all', pageIndex: -1 },
      }),
    ).toThrow()
    expect(
      decodeResultWorkerResponse({
        type: 'response',
        requestId: 1,
        operation: 'treeReveal',
        value: {
          path: '/volume/item.bin',
          ancestorPaths: ['/volume'],
          relativeIndex: null,
          visibleIndex: null,
        },
      }),
    ).toBeDefined()
    expect(
      decodeResultWorkerResponse({
        type: 'response',
        requestId: 2,
        operation: 'treeSelectionStatuses',
        value: [
          {
            path: '/volume',
            state: 'mixed',
            includedByPath: null,
            includedByName: null,
          },
        ],
      }),
    ).toBeDefined()
  })

  it('decodes sparse byte counts above Number.MAX_SAFE_INTEGER while rejecting invalid numbers', () => {
    const decodeBytes = Schema.decodeUnknownSync(ByteCount)
    const sixteenPib = 2 ** 54
    const saturatedI64Max = JSON.parse('9223372036854775807')

    expect(decodeBytes(0)).toBe(0)
    expect(decodeBytes(sixteenPib)).toBe(sixteenPib)
    expect(decodeBytes(saturatedI64Max)).toBe(saturatedI64Max)
    expect(() => decodeBytes(-1)).toThrow()
    expect(() => decodeBytes(1.5)).toThrow()
    expect(() => decodeBytes(Number.NaN)).toThrow()
    expect(() => decodeBytes(Number.POSITIVE_INFINITY)).toThrow()

    const snapshot = decodeResultReadySnapshot({
      scanId: 'scan-sparse-1',
      summary: { total: 1, safe: 0, review: 1, large: 1, stale: 0 },
      page: {
        rows: [
          {
            path: '/private/tmp/sparse',
            name: 'sparse',
            kind: 'dir',
            deletionAuthorized: true,
            logicalBytes: saturatedI64Max,
            estimatedCleanupBytes: saturatedI64Max,
            verdict: 'review',
            large: true,
            stale: false,
            reason: 'large',
          },
        ],
        pageIndex: 0,
        pageCount: 1,
        from: 1,
        to: 1,
        total: 1,
      },
      treemap: {
        rootPath: '/',
        rootName: '/',
        logicalBytes: saturatedI64Max,
        detail: 'medium',
        cells: [
          {
            path: '/private/tmp/sparse/f.sparse',
            parentPath: '/private/tmp/sparse',
            name: 'f.sparse',
            kind: 'file',
            logicalBytes: sixteenPib,
            depth: 1,
            verdict: 'review',
            hasChildren: false,
            x: 0,
            y: 0,
            width: 1,
            height: 1,
          },
        ],
        ancestors: [{ path: '/', name: '/' }],
        hiddenItems: 0,
      },
      gaps: [],
      gapTotal: 0,
      unknownGapTotal: 0,
      policySkips: 0,
      cancelled: false,
      incomplete: false,
    })

    expect(snapshot.treemap.logicalBytes).toBe(saturatedI64Max)
    expect(snapshot.treemap.cells[0]?.logicalBytes).toBe(sixteenPib)
  })
})
