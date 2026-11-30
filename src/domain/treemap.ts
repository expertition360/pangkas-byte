/**
 * Treemap geometry for the results view.
 *
 * `squarify` is a general-purpose layout choice for this product. TreeSize
 * does not document its tiling algorithm, so this module intentionally makes
 * no claim that the two implementations use the same algorithm.
 */

export interface TreemapItem {
  path: string
  name: string
  size: number
}

export interface TreemapRect {
  path: string
  name: string
  size: number
  x: number
  y: number
  width: number
  height: number
}

interface QueuedItem extends TreemapItem {
  area: number
}

function compareItems(a: TreemapItem, b: TreemapItem): number {
  return b.size - a.size || a.path.localeCompare(b.path)
}

/**
 * Lay out positive items into a rectangle using a stable squarified strategy.
 * This is kept as a small primitive so sibling invariants can be tested.
 */
export function squarify(
  items: ReadonlyArray<TreemapItem>,
  width: number,
  height: number,
): TreemapRect[] {
  if (
    !Number.isFinite(width) ||
    !Number.isFinite(height) ||
    width <= 0 ||
    height <= 0 ||
    items.length === 0
  ) {
    return []
  }

  const usable = [...items]
    .filter((item) => Number.isFinite(item.size) && item.size > 0)
    .sort(compareItems)
  if (usable.length === 0) return []

  const totalSize = usable.reduce((sum, item) => sum + item.size, 0)
  if (!Number.isFinite(totalSize) || totalSize <= 0) return []
  const scale = (width * height) / totalSize
  if (!Number.isFinite(scale) || scale <= 0) return []
  const queue: QueuedItem[] = usable.map((item) => ({
    ...item,
    area: item.size * scale,
  }))

  const rects: TreemapRect[] = []
  let x = 0
  let y = 0
  let remainingWidth = width
  let remainingHeight = height
  let head = 0

  while (head < queue.length) {
    const verticalStrip = remainingWidth >= remainingHeight
    const filledExtent = verticalStrip ? remainingHeight : remainingWidth
    if (!Number.isFinite(filledExtent) || filledExtent <= 0) break

    const first = queue[head]
    if (first === undefined) break
    const maxArea = first.area
    let minArea = first.area
    let rowTotal = first.area
    let consumed = 1
    let best = worstRatio(rowTotal, maxArea, minArea, filledExtent)

    while (head + consumed < queue.length) {
      const candidate = queue[head + consumed]
      if (candidate === undefined) break
      const nextTotal = rowTotal + candidate.area
      const nextMin = candidate.area
      const candidateRatio = worstRatio(
        nextTotal,
        maxArea,
        nextMin,
        filledExtent,
      )
      if (candidateRatio <= best) {
        rowTotal = nextTotal
        minArea = nextMin
        best = candidateRatio
        consumed += 1
      } else {
        break
      }
    }

    const thickness = rowTotal / filledExtent
    if (!Number.isFinite(thickness) || thickness <= 0) break
    let offset = 0
    for (let index = head; index < head + consumed; index += 1) {
      const item = queue[index]
      if (item === undefined) break
      const length = item.area / thickness
      if (!Number.isFinite(length) || length < 0) continue
      rects.push({
        path: item.path,
        name: item.name,
        size: item.size,
        ...(verticalStrip
          ? { x, y: y + offset, width: thickness, height: length }
          : { x: x + offset, y, width: length, height: thickness }),
      })
      offset += length
    }

    if (verticalStrip) {
      x += thickness
      remainingWidth -= thickness
    } else {
      y += thickness
      remainingHeight -= thickness
    }

    head += consumed
  }

  return rects
}

/**
 * Worst aspect ratio of a descending-sorted row laid along `sideLength`.
 * For descending areas `maxArea >= ... >= minArea > 0`, the extreme ratios
 * occur strictly at `maxArea` and `minArea`.
 */
function worstRatio(
  total: number,
  maxArea: number,
  minArea: number,
  sideLength: number,
): number {
  if (
    !Number.isFinite(total) ||
    !Number.isFinite(sideLength) ||
    total <= 0 ||
    sideLength <= 0 ||
    minArea <= 0
  ) {
    return Number.POSITIVE_INFINITY
  }
  const thicknessSq = (total / sideLength) ** 2
  if (thicknessSq <= 0 || !Number.isFinite(thicknessSq)) {
    return Number.POSITIVE_INFINITY
  }
  return Math.max(thicknessSq / minArea, maxArea / thicknessSq)
}
