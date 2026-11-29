import { describe, expect, it } from 'vitest'
import { squarify, type TreemapItem } from './treemap'

function tilesCanvas(
  rects: Array<{ x: number; y: number; width: number; height: number }>,
  width: number,
  height: number,
): boolean {
  const total = rects.reduce((sum, r) => sum + r.width * r.height, 0)
  return Math.abs(total - width * height) < 1
}

describe('squarify', () => {
  it('tiles the canvas exactly for a uniform set', () => {
    const items: TreemapItem[] = [
      { path: '/a', name: 'a', size: 100 },
      { path: '/b', name: 'b', size: 100 },
      { path: '/c', name: 'c', size: 100 },
      { path: '/d', name: 'd', size: 100 },
    ]
    const rects = squarify(items, 400, 200)
    expect(tilesCanvas(rects, 400, 200)).toBe(true)
    expect(rects).toHaveLength(4)
  })

  it('keeps rectangles inside bounds and non-overlapping', () => {
    const items: TreemapItem[] = [50, 30, 20, 15, 10, 8, 5, 3].map(
      (size, i) => ({
        path: `/p${i}`,
        name: `p${i}`,
        size,
      }),
    )
    const rects = squarify(items, 640, 380)
    for (const rect of rects) {
      expect(rect.x).toBeGreaterThanOrEqual(-0.5)
      expect(rect.y).toBeGreaterThanOrEqual(-0.5)
      expect(rect.x + rect.width).toBeLessThanOrEqual(641)
      expect(rect.y + rect.height).toBeLessThanOrEqual(381)
    }
    // Pairwise overlap check is O(n²) but n is small in this test.
    // Shared edges may differ by float dust; require real overlap area
    // (> 0.01 px²) before failing.
    for (let i = 0; i < rects.length; i++) {
      for (let j = i + 1; j < rects.length; j++) {
        const a = rects[i]!
        const b = rects[j]!
        const overlapWidth =
          Math.min(a.x + a.width, b.x + b.width) - Math.max(a.x, b.x)
        const overlapHeight =
          Math.min(a.y + a.height, b.y + b.height) - Math.max(a.y, b.y)
        const overlapArea =
          Math.max(0, overlapWidth) * Math.max(0, overlapHeight)
        expect(overlapArea).toBeLessThan(0.01)
      }
    }
  })

  it('produces near-square cells for uniform items', () => {
    const items: TreemapItem[] = Array.from({ length: 16 }, (_, i) => ({
      path: `/${i}`,
      name: `${i}`,
      size: 10,
    }))
    const rects = squarify(items, 400, 400)
    const worst = Math.max(
      ...rects.map((r) => {
        const ratio = r.width / r.height
        return Math.max(ratio, 1 / ratio)
      }),
    )
    // Squarified layouts keep worst aspect modest for equal areas.
    expect(worst).toBeLessThan(2.5)
  })

  it('skips zero-size items and handles empty input', () => {
    expect(squarify([], 100, 100)).toEqual([])
    const rects = squarify(
      [
        { path: '/zero', name: 'zero', size: 0 },
        { path: '/one', name: 'one', size: 10 },
      ],
      100,
      100,
    )
    expect(rects.map((r) => r.name)).toEqual(['one'])
  })

  it('is deterministic for identical inputs', () => {
    const items: TreemapItem[] = [9, 7, 5, 3].map((size, i) => ({
      path: `/${i}`,
      name: `${i}`,
      size,
    }))
    expect(squarify(items, 300, 300)).toEqual(squarify(items, 300, 300))
  })

  it('ignores non-finite inputs without producing NaN geometry', () => {
    expect(
      squarify([{ path: '/a', name: 'a', size: 10 }], Number.NaN, 100),
    ).toEqual([])
    const rects = squarify(
      [
        { path: '/inf', name: 'inf', size: Number.POSITIVE_INFINITY },
        { path: '/nan', name: 'nan', size: Number.NaN },
        { path: '/ok', name: 'ok', size: 42 },
      ],
      200,
      100,
    )
    expect(rects).toHaveLength(1)
    expect(rects[0]?.path).toBe('/ok')
    expect(Number.isFinite(rects[0]?.width)).toBe(true)
    expect(Number.isFinite(rects[0]?.height)).toBe(true)
  })
})
