import { describe, expect, it } from 'vitest'
import type { DirNode, ScanResult, TreeNode } from '../domain/scan-wire'
import {
  emptyResultSelection,
  includeResultPath,
  PreparedResultModel,
  type ResultTreeSelectionView,
} from '../domain/result-model'
import {
  emptyResultSelectionView,
  isEmptyResultSelection,
  legacySelectionStatus,
  legacySelectionViewFromTree,
  loadExplorerSelectionView,
} from './explorer-selection'

const systemInfo = {
  homePath: '/Users/demo',
  platform: 'darwin' as const,
  nowEpochSecs: 1_700_000_000,
}

function fileNode(path: string, logicalBytes: number): TreeNode {
  return {
    kind: 'file',
    file: {
      path,
      logicalBytes,
      allocatedBytes: logicalBytes,
      modifiedTime: systemInfo.nowEpochSecs - 1_000,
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

function scanWithRoot(root: DirNode): ScanResult {
  return {
    root,
    cancelled: false,
    entriesSeen: root.directories + root.notableFiles,
    policySkips: 0,
    durationMs: 1,
    gaps: [],
    gapOverflow: 0,
    scanId: 'scan-selection',
  }
}

function makeFixture(): PreparedResultModel {
  const fixture = {
    leafPath: '/Users/demo/.npm/_cacache/index.json',
    siblingPath: '/Users/demo/notes.txt',
    unknownPath: '/Users/demo/unknown.bin',
  }
  const cache = directory('/Users/demo/.npm/_cacache', [
    fileNode(fixture.leafPath, 200),
  ])
  const npm = directory('/Users/demo/.npm', [{ kind: 'dir', dir: cache }])
  return new PreparedResultModel(
    scanWithRoot(
      directory('/Users/demo', [
        { kind: 'dir', dir: npm },
        fileNode(fixture.siblingPath, 50),
      ]),
    ),
    systemInfo,
    { staleDays: 90, largeMb: 100 },
  )
}

describe('explorer selection view', () => {
  it('detects an empty selection', () => {
    expect(isEmptyResultSelection(emptyResultSelection())).toBe(true)
    expect(
      isEmptyResultSelection(includeResultPath(emptyResultSelection(), '/a')),
    ).toBe(false)
    expect(
      isEmptyResultSelection({
        matchingFilters: ['safe'],
        includedPaths: [],
        excludedPaths: [],
      }),
    ).toBe(false)
    expect(
      isEmptyResultSelection({
        matchingFilters: [],
        includedPaths: [],
        excludedPaths: ['/a'],
      }),
    ).toBe(true)
  })

  it('maps tree-only mixed state to unselected', () => {
    expect(legacySelectionStatus('selected')).toBe('selected')
    expect(legacySelectionStatus('included')).toBe('included')
    expect(legacySelectionStatus('unselected')).toBe('unselected')
    expect(legacySelectionStatus('mixed')).toBe('unselected')
  })

  it('preserves the authoritative summary and status order', () => {
    const view: ResultTreeSelectionView = {
      summary: { selectedCount: 1, estimatedCleanupBytes: 42, folderCount: 1 },
      statuses: [
        {
          path: '/root/dir',
          state: 'selected',
          includedByPath: null,
          includedByName: null,
        },
        {
          path: '/root/other',
          state: 'mixed',
          includedByPath: null,
          includedByName: null,
        },
      ],
    }
    expect(legacySelectionViewFromTree(view)).toEqual({
      summary: { selectedCount: 1, estimatedCleanupBytes: 42, folderCount: 1 },
      statuses: [
        {
          path: '/root/dir',
          state: 'selected',
          includedByPath: null,
          includedByName: null,
        },
        {
          path: '/root/other',
          state: 'unselected',
          includedByPath: null,
          includedByName: null,
        },
      ],
    })
  })

  it('matches the legacy oracle on root, context, and unknown paths', () => {
    const model = makeFixture()
    const paths = [
      '/Users/demo',
      '/Users/demo/.npm',
      '/Users/demo/.npm/_cacache',
      '/Users/demo/.npm/_cacache/index.json',
      '/Users/demo/notes.txt',
      '/Users/demo/unknown.bin',
    ]

    // A selected leaf: ancestors and the root are context, not selected.
    const leafSelection = includeResultPath(
      emptyResultSelection(),
      '/Users/demo/.npm/_cacache/index.json',
    )
    expect(
      legacySelectionViewFromTree(model.treeSelection(leafSelection, paths)),
    ).toEqual(model.selectionView(leafSelection, paths))

    // A selected folder: its own status stays selected; descendants inherit.
    const folderSelection = includeResultPath(
      emptyResultSelection(),
      '/Users/demo/.npm/_cacache',
    )
    expect(
      legacySelectionViewFromTree(model.treeSelection(folderSelection, paths)),
    ).toEqual(model.selectionView(folderSelection, paths))
  })

  it('answers an empty selection without touching the source', async () => {
    let calls = 0
    const view = await loadExplorerSelectionView(
      {
        treeSelection: () => {
          calls += 1
          return Promise.reject(new Error('should not read'))
        },
      },
      emptyResultSelection(),
      ['/a', '/b'],
    )
    expect(calls).toBe(0)
    expect(view).toEqual(emptyResultSelectionView())
  })

  it('keeps the source error contract for a non-empty selection', async () => {
    const error = new Error('selection unavailable')
    await expect(
      loadExplorerSelectionView(
        { treeSelection: () => Promise.reject(error) },
        includeResultPath(emptyResultSelection(), '/a'),
        ['/a'],
      ),
    ).rejects.toThrow(error)
  })

  it('reads and converts through the tree cache source', async () => {
    const selection = includeResultPath(emptyResultSelection(), '/root/dir')
    const read = await loadExplorerSelectionView(
      {
        treeSelection: async (received, paths) => {
          expect(received).toEqual(selection)
          expect(paths).toEqual(['/root/dir'])
          return {
            summary: {
              selectedCount: 1,
              estimatedCleanupBytes: 8,
              folderCount: 1,
            },
            statuses: [
              {
                path: '/root/dir',
                state: 'mixed',
                includedByPath: null,
                includedByName: null,
              },
            ],
          }
        },
      },
      selection,
      ['/root/dir'],
    )
    expect(read.summary.selectedCount).toBe(1)
    expect(read.statuses).toEqual([
      {
        path: '/root/dir',
        state: 'unselected',
        includedByPath: null,
        includedByName: null,
      },
    ])
  })
})
