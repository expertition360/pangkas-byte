import { describe, expect, it } from 'vitest'
import type { DirNode, FileNode, TreeNode } from './scan-wire'
import {
  buildHierarchicalTreemap,
  type DirectoryIndex,
} from './hierarchical-treemap'

function file(path: string, logicalBytes: number): TreeNode {
  const value: FileNode = {
    path,
    logicalBytes,
    allocatedBytes: logicalBytes,
    modifiedTime: 1_700_000_000,
    isSymlink: false,
    duplicateLink: false,
    countsTowardUnique: true,
  }
  return { kind: 'file', file: value }
}

function dir(path: string, children: TreeNode[]): DirNode {
  const logicalBytes = children.reduce(
    (total, child) =>
      total +
      (child.kind === 'dir' ? child.dir.logicalBytes : child.file.logicalBytes),
    0,
  )
  return {
    path,
    logicalBytes,
    allocatedBytes: logicalBytes,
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

function indexFor(root: DirNode): DirectoryIndex {
  const directories = new Map<string, DirNode>([[root.path, root]])
  const parents = new Map<string, string | null>([[root.path, null]])
  const stack = [root]
  while (stack.length > 0) {
    const parent = stack.pop()
    if (parent === undefined) break
    for (const child of parent.children) {
      if (child.kind !== 'dir') continue
      directories.set(child.dir.path, child.dir)
      parents.set(child.dir.path, parent.path)
      stack.push(child.dir)
    }
  }
  return { scanRoot: root, directories, parents }
}

describe('buildHierarchicalTreemap', () => {
  it('nests descendants and supports a selected directory branch', () => {
    const media = dir('/disk/media', [
      file('/disk/media/archive.mov', 500),
      file('/disk/media/trailer.mov', 200),
    ])
    const root = dir('/disk', [
      { kind: 'dir', dir: media },
      file('/disk/readme.txt', 300),
    ])
    const index = indexFor(root)

    const wholeDisk = buildHierarchicalTreemap(
      index,
      '/disk',
      'high',
      () => 'safe',
    )
    expect(
      wholeDisk.cells.find((cell) => cell.path === '/disk/media'),
    ).toMatchObject({
      kind: 'dir',
      depth: 1,
      hasChildren: true,
    })
    expect(
      wholeDisk.cells.find((cell) => cell.path === '/disk/media/archive.mov'),
    ).toMatchObject({ parentPath: '/disk/media', depth: 2 })

    const mediaOnly = buildHierarchicalTreemap(
      index,
      '/disk/media',
      'high',
      () => 'review',
    )
    expect(mediaOnly.rootPath).toBe('/disk/media')
    expect(mediaOnly.ancestors.map((ancestor) => ancestor.path)).toEqual([
      '/disk',
      '/disk/media',
    ])
    expect(
      mediaOnly.cells.every((cell) => cell.parentPath === '/disk/media'),
    ).toBe(true)
  })

  it('keeps the rendered cell count bounded and reports thresholded items', () => {
    const root = dir(
      '/disk',
      Array.from({ length: 1_000 }, (_, index) =>
        file(`/disk/file-${index}`, 1_000 - index),
      ),
    )

    const view = buildHierarchicalTreemap(
      indexFor(root),
      '/disk',
      'low',
      () => 'other',
    )

    expect(view.cells.length).toBeLessThanOrEqual(80)
    expect(view.hiddenItems).toBe(986)
    expect(view.logicalBytes).toBe(root.logicalBytes)
    expect(
      view.cells.find((cell) => cell.path.endsWith('\u0000detail-threshold')),
    ).toMatchObject({
      kind: 'aggregate',
      logicalBytes: 486_591,
    })
  })

  it('enforces one global cell budget across nested directories', () => {
    const root = dir(
      '/disk',
      Array.from({ length: 12 }, (_, directoryIndex) => ({
        kind: 'dir' as const,
        dir: dir(
          `/disk/dir-${directoryIndex}`,
          Array.from({ length: 40 }, (_, fileIndex) =>
            file(`/disk/dir-${directoryIndex}/file-${fileIndex}`, 1_000),
          ),
        ),
      })),
    )

    const view = buildHierarchicalTreemap(
      indexFor(root),
      '/disk',
      'high',
      () => 'safe',
    )

    expect(view.cells.length).toBeLessThanOrEqual(220)
    expect(view.hiddenItems).toBeGreaterThan(0)
    // Breadth-first expansion keeps all 12 top-level sibling folders visible
    // before spending budget on deep descendants.
    const topLevelDirs = view.cells.filter((cell) => cell.depth === 1)
    expect(topLevelDirs).toHaveLength(12)
  })

  it('reserves area for rollup bytes not represented by child nodes', () => {
    const cache = dir('/disk/cache', [file('/disk/cache/index.json', 12)])
    cache.logicalBytes = 1_200
    cache.allocatedBytes = 1_200
    const root = dir('/disk', [{ kind: 'dir', dir: cache }])

    const view = buildHierarchicalTreemap(
      indexFor(root),
      '/disk/cache',
      'high',
      () => 'other',
    )

    expect(
      view.cells.find((cell) => cell.path.endsWith('\u0000rollup-remainder')),
    ).toMatchObject({
      name: 'Other files in folder',
      kind: 'aggregate',
      logicalBytes: 1_188,
    })
  })

  it('places recursive folded bytes only inside their owning directory', () => {
    const cache = dir('/disk/cache', [file('/disk/cache/index.json', 100)])
    cache.logicalBytes = 1_000
    cache.allocatedBytes = 1_000
    cache.foldedFiles = 1
    cache.foldedBytes = 900
    const root = dir('/disk', [{ kind: 'dir', dir: cache }])
    root.foldedFiles = cache.foldedFiles
    root.foldedBytes = cache.foldedBytes

    const view = buildHierarchicalTreemap(
      indexFor(root),
      '/disk',
      'high',
      () => 'other',
    )

    expect(
      view.cells.filter((cell) => cell.path.endsWith('\u0000folded-files')),
    ).toMatchObject([
      {
        path: '/disk/cache\u0000folded-files',
        logicalBytes: 900,
      },
    ])
  })

  it('does not allocate area twice for duplicate hardlinks', () => {
    const first = file('/disk/first.bin', 100)
    const duplicate = file('/disk/duplicate.bin', 100)
    if (duplicate.kind === 'file') {
      duplicate.file.duplicateLink = true
      duplicate.file.countsTowardUnique = false
    }
    const root = dir('/disk', [first, duplicate])
    root.logicalBytes = 100
    root.allocatedBytes = 100

    const view = buildHierarchicalTreemap(
      indexFor(root),
      '/disk',
      'high',
      () => 'review',
    )

    expect(view.cells.map((cell) => cell.path)).toEqual(['/disk/first.bin'])
    expect(view.logicalBytes).toBe(100)
    expect(view.hiddenItems).toBe(1)
  })

  it('emits a truthful aggregate when every individual cell is too small', () => {
    const itemCount = 100_000
    const root = dir(
      '/disk',
      Array.from({ length: itemCount }, (_, index) =>
        file(`/disk/file-${index}`, index + 1),
      ),
    )

    const view = buildHierarchicalTreemap(
      indexFor(root),
      '/disk',
      'medium',
      () => 'safe',
    )
    const aggregate = view.cells.find((cell) =>
      cell.path.endsWith('\u0000detail-threshold'),
    )

    expect(view.cells.length).toBeGreaterThan(0)
    expect(view.cells.length).toBeLessThanOrEqual(140)
    expect(aggregate?.kind).toBe('aggregate')
    expect(aggregate?.logicalBytes).toBeGreaterThan(0)
    expect(view.hiddenItems).toBeGreaterThanOrEqual(
      itemCount - view.cells.length,
    )
  })
})
