/**
 * Bounded hierarchical treemap presentation.
 *
 * TreeSize documents a nested folder hierarchy whose rectangle areas follow
 * the active size metric. It culls tiles below a detail threshold instead of
 * turning the full scan into DOM. This module follows that contract while
 * keeping layout work bounded for very large directory trees.
 *
 * TreeSize does not document its exact tiling algorithm. Pangkas Byte uses the
 * repository's tested squarified layout as an explicit implementation choice.
 */

import type { DirNode, TreeNode } from './scan-wire'
import { squarify } from './treemap'

export type TreemapDetail = 'low' | 'medium' | 'high'
export type TreemapVerdict = 'safe' | 'review' | 'other'

export interface HierarchicalTreemapCell {
  path: string
  parentPath: string
  name: string
  kind: 'dir' | 'file' | 'aggregate'
  logicalBytes: number
  depth: number
  verdict: TreemapVerdict
  hasChildren: boolean
  x: number
  y: number
  width: number
  height: number
}

export interface TreemapAncestor {
  path: string
  name: string
}

export interface HierarchicalTreemapView {
  rootPath: string
  rootName: string
  logicalBytes: number
  detail: TreemapDetail
  cells: HierarchicalTreemapCell[]
  ancestors: TreemapAncestor[]
  hiddenItems: number
}

export interface DirectoryIndex {
  scanRoot: DirNode
  directories: ReadonlyMap<string, DirNode>
  parents: ReadonlyMap<string, string | null>
}

interface LayoutCandidate {
  path: string
  name: string
  kind: HierarchicalTreemapCell['kind']
  logicalBytes: number
  dir: DirNode | null
  sourceItems: number
}

interface CandidateSet {
  positive: LayoutCandidate[]
  zeroSizeItems: number
}

interface Bounds {
  x: number
  y: number
  width: number
  height: number
}

const VIEW_WIDTH = 1_000
const VIEW_HEIGHT = 460
const CELL_GAP = 2
export const TREEMAP_FOLDER_HEADER_HEIGHT = 28

const DETAIL_CONFIG = {
  low: { maxCells: 80, childrenPerFolder: 14, minimumArea: 320 },
  medium: { maxCells: 140, childrenPerFolder: 24, minimumArea: 130 },
  high: { maxCells: 220, childrenPerFolder: 40, minimumArea: 48 },
} satisfies Record<
  TreemapDetail,
  { maxCells: number; childrenPerFolder: number; minimumArea: number }
>

function pathName(path: string): string {
  const normalized = path.replaceAll('\\', '/')
  const name = normalized.split('/').filter(Boolean).pop()
  return name ?? path
}

function candidateFor(node: TreeNode): LayoutCandidate {
  if (node.kind === 'dir') {
    return {
      path: node.dir.path,
      name: pathName(node.dir.path),
      kind: 'dir',
      logicalBytes: node.dir.logicalBytes,
      dir: node.dir,
      sourceItems:
        1 + node.dir.directories + node.dir.notableFiles + node.dir.foldedFiles,
    }
  }
  return {
    path: node.file.path,
    name: pathName(node.file.path),
    kind: 'file',
    logicalBytes: node.file.countsTowardUnique ? node.file.logicalBytes : 0,
    dir: null,
    sourceItems: 1,
  }
}

function candidatesFor(dir: DirNode): CandidateSet {
  const candidates = dir.children.map(candidateFor)
  let representedBytes = candidates.reduce(
    (total, candidate) => total + candidate.logicalBytes,
    0,
  )
  const childDirectories = dir.children.flatMap((child) =>
    child.kind === 'dir' ? [child.dir] : [],
  )
  const descendantFoldedFiles = childDirectories.reduce(
    (total, child) => total + child.foldedFiles,
    0,
  )
  const descendantFoldedBytes = childDirectories.reduce(
    (total, child) => total + child.foldedBytes,
    0,
  )
  const directFoldedFiles = Math.max(0, dir.foldedFiles - descendantFoldedFiles)
  const directFoldedBytes = Math.max(0, dir.foldedBytes - descendantFoldedBytes)
  if (directFoldedFiles > 0 && directFoldedBytes > 0) {
    candidates.push({
      path: `${dir.path}\u0000folded-files`,
      name: `[${directFoldedFiles.toLocaleString()} folded files]`,
      kind: 'aggregate',
      logicalBytes: directFoldedBytes,
      dir: null,
      sourceItems: directFoldedFiles,
    })
    representedBytes += directFoldedBytes
  }
  const remainderBytes = Math.max(0, dir.logicalBytes - representedBytes)
  if (remainderBytes > 0) {
    candidates.push({
      path: `${dir.path}\u0000rollup-remainder`,
      name: 'Other files in folder',
      kind: 'aggregate',
      logicalBytes: remainderBytes,
      dir: null,
      // A rollup remainder has no exact entry count. Counting one hidden
      // source is conservative and prevents an unmeasured area reading as
      // fully represented.
      sourceItems: 1,
    })
  }
  const expectedItems = dir.directories + dir.notableFiles + dir.foldedFiles
  const representedItems = candidates.reduce(
    (total, candidate) => total + candidate.sourceItems,
    0,
  )
  const zeroSizeItems =
    candidates
      .filter((candidate) => candidate.logicalBytes <= 0)
      .reduce((total, candidate) => total + candidate.sourceItems, 0) +
    Math.max(0, expectedItems - representedItems)
  return {
    positive: candidates
      .filter((candidate) => candidate.logicalBytes > 0)
      .sort((left, right) => right.logicalBytes - left.logicalBytes),
    zeroSizeItems,
  }
}

function ancestorsFor(
  rootPath: string,
  directories: ReadonlyMap<string, DirNode>,
  parents: ReadonlyMap<string, string | null>,
): TreemapAncestor[] {
  const ancestors: TreemapAncestor[] = []
  let cursor: string | null = rootPath
  while (cursor !== null) {
    const dir = directories.get(cursor)
    if (dir === undefined) break
    ancestors.unshift({ path: cursor, name: pathName(cursor) })
    cursor = parents.get(cursor) ?? null
  }
  return ancestors
}

interface PendingDirectoryLayout {
  dir: DirNode
  bounds: Bounds
  depth: number
  descendantItems: number
}

/**
 * Build one TreeSize-style view for the selected directory branch.
 * Directories are expanded breadth-first so top-level siblings claim budget
 * before deep descendants, and parents always precede their children in paint
 * order.
 */
export function buildHierarchicalTreemap(
  index: DirectoryIndex,
  requestedRootPath: string,
  detail: TreemapDetail,
  verdictForPath: (path: string) => TreemapVerdict,
): HierarchicalTreemapView {
  const root = index.directories.get(requestedRootPath) ?? index.scanRoot
  const config = DETAIL_CONFIG[detail]
  const cells: HierarchicalTreemapCell[] = []
  let hiddenItems = 0

  const queue: PendingDirectoryLayout[] = [
    {
      dir: root,
      bounds: { x: 0, y: 0, width: VIEW_WIDTH, height: VIEW_HEIGHT },
      depth: 1,
      descendantItems: 0,
    },
  ]

  let head = 0
  while (head < queue.length) {
    const task = queue[head]
    head += 1
    if (task === undefined) break
    if (cells.length >= config.maxCells) {
      hiddenItems += task.descendantItems
      continue
    }

    const { dir, bounds, depth } = task
    const candidates = candidatesFor(dir)
    hiddenItems += candidates.zeroSizeItems
    const all = candidates.positive
    if (all.length === 0) continue

    const remainingBudget = config.maxCells - cells.length
    let visibleLimit = Math.min(
      config.childrenPerFolder,
      remainingBudget,
      all.length,
    )
    if (visibleLimit < all.length && visibleLimit === remainingBudget) {
      visibleLimit = Math.max(0, visibleLimit - 1)
    }
    const visible = all.slice(0, visibleLimit)
    const omitted = all.slice(visibleLimit)
    const omittedBytes = omitted.reduce(
      (sum, candidate) => sum + candidate.logicalBytes,
      0,
    )
    hiddenItems += omitted.reduce(
      (sum, candidate) => sum + candidate.sourceItems,
      0,
    )

    const layoutCandidates = [...visible]
    if (omittedBytes > 0) {
      layoutCandidates.push({
        path: `${dir.path}\u0000detail-threshold`,
        name: 'Below detail threshold',
        kind: 'aggregate',
        logicalBytes: omittedBytes,
        dir: null,
        // Omitted source items were counted above. This synthetic cell only
        // makes their byte area visible.
        sourceItems: 0,
      })
    }

    const layoutItems = layoutCandidates.map((candidate) => ({
      path: candidate.path,
      name: candidate.name,
      size: candidate.logicalBytes,
    }))
    const rects = squarify(layoutItems, bounds.width, bounds.height)
    const byPath = new Map(
      layoutCandidates.map((candidate) => [candidate.path, candidate]),
    )

    for (const rect of rects) {
      const candidate = byPath.get(rect.path)
      if (candidate === undefined) continue
      if (cells.length >= config.maxCells) {
        hiddenItems += candidate.sourceItems
        continue
      }

      const width = Math.max(0, rect.width - CELL_GAP)
      const height = Math.max(0, rect.height - CELL_GAP)
      const area = width * height
      const hasChildren =
        candidate.dir !== null &&
        (candidate.dir.children.length > 0 || candidate.dir.foldedFiles > 0)
      if (
        area < config.minimumArea ||
        width < 4 ||
        height < 4 ||
        (hasChildren &&
          (width < TREEMAP_FOLDER_HEADER_HEIGHT ||
            height < TREEMAP_FOLDER_HEADER_HEIGHT))
      ) {
        hiddenItems += candidate.sourceItems
        continue
      }

      const cell: HierarchicalTreemapCell = {
        path: candidate.path,
        parentPath: dir.path,
        name: candidate.name,
        kind: candidate.kind,
        logicalBytes: candidate.logicalBytes,
        depth,
        verdict: verdictForPath(candidate.path),
        hasChildren,
        x: bounds.x + rect.x,
        y: bounds.y + rect.y,
        width,
        height,
      }
      cells.push(cell)

      if (candidate.kind === 'aggregate') {
        hiddenItems += candidate.sourceItems
        continue
      }
      if (candidate.dir === null) continue
      const descendantItems = Math.max(0, candidate.sourceItems - 1)
      if (!hasChildren) {
        hiddenItems += descendantItems
        continue
      }

      if (width >= 92 && height >= 58) {
        const nestedBounds: Bounds = {
          x: cell.x + CELL_GAP,
          y: cell.y + TREEMAP_FOLDER_HEADER_HEIGHT,
          width: Math.max(0, width - CELL_GAP * 2),
          height: Math.max(0, height - TREEMAP_FOLDER_HEADER_HEIGHT - CELL_GAP),
        }
        queue.push({
          dir: candidate.dir,
          bounds: nestedBounds,
          depth: depth + 1,
          descendantItems,
        })
      } else {
        hiddenItems += descendantItems
      }
    }
  }

  return {
    rootPath: root.path,
    rootName: pathName(root.path),
    logicalBytes: root.logicalBytes,
    detail,
    cells,
    ancestors: ancestorsFor(root.path, index.directories, index.parents),
    hiddenItems,
  }
}
