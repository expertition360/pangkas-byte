import { describe, expect, it } from 'vitest'
import type { HierarchicalTreemapView } from '../domain/hierarchical-treemap'
import {
  BAOBAB_CENTER,
  BAOBAB_MIN_ANGLE,
  baobabItemColor,
  buildBaobabRingsLayout,
  describeAnnularSectorPath,
} from './baobab-chart'

function sampleView(): HierarchicalTreemapView {
  return {
    rootPath: '/Users/demo',
    rootName: 'demo',
    logicalBytes: 1_000,
    detail: 'medium',
    ancestors: [{ path: '/Users/demo', name: 'demo' }],
    hiddenItems: 0,
    cells: [
      {
        path: '/Users/demo/Movies',
        parentPath: '/Users/demo',
        name: 'Movies',
        kind: 'dir',
        logicalBytes: 600,
        depth: 1,
        verdict: 'review',
        hasChildren: true,
        x: 0,
        y: 0,
        width: 600,
        height: 460,
      },
      {
        path: '/Users/demo/Movies/clip.mov',
        parentPath: '/Users/demo/Movies',
        name: 'clip.mov',
        kind: 'file',
        logicalBytes: 600,
        depth: 2,
        verdict: 'review',
        hasChildren: false,
        x: 2,
        y: 28,
        width: 596,
        height: 430,
      },
      {
        path: '/Users/demo/.npm',
        parentPath: '/Users/demo',
        name: '.npm',
        kind: 'dir',
        logicalBytes: 398,
        depth: 1,
        verdict: 'safe',
        hasChildren: true,
        x: 600,
        y: 0,
        width: 398,
        height: 460,
      },
      {
        path: '/Users/demo/tiny.txt',
        parentPath: '/Users/demo',
        name: 'tiny.txt',
        kind: 'file',
        logicalBytes: 2,
        depth: 1,
        verdict: 'review',
        hasChildren: false,
        x: 998,
        y: 0,
        width: 2,
        height: 460,
      },
    ],
  }
}

describe('baobab-chart', () => {
  it('lays out concentric ring sectors sorted largest-first and culls tiny arcs below BAOBAB_MIN_ANGLE', () => {
    const layout = buildBaobabRingsLayout(sampleView(), 'medium')
    const paths = layout.sectors.map((sector) => sector.cell.path)

    expect(paths).toContain('/Users/demo/Movies')
    expect(paths).toContain('/Users/demo/.npm')
    expect(paths).toContain('/Users/demo/Movies/clip.mov')
    expect(paths).not.toContain('/Users/demo/tiny.txt')

    const movies = layout.sectors.find(
      (sector) => sector.cell.path === '/Users/demo/Movies',
    )
    const clip = layout.sectors.find(
      (sector) => sector.cell.path === '/Users/demo/Movies/clip.mov',
    )
    const npm = layout.sectors.find(
      (sector) => sector.cell.path === '/Users/demo/.npm',
    )
    expect(movies?.depth).toBe(1)
    expect(movies?.angle).toBeCloseTo(Math.PI * 2 * 0.6, 4)
    expect(movies?.continued).toBe(false)
    expect(clip?.depth).toBe(2)
    expect(clip?.minRadius).toBeCloseTo(movies?.maxRadius ?? 0, 4)
    expect(clip?.startAngle).toBeCloseTo(movies?.startAngle ?? 0, 4)
    expect(clip?.angle).toBeCloseTo(movies?.angle ?? 0, 4)
    expect(npm?.continued).toBe(true)
    expect(npm?.continuedArcData).not.toBeNull()
    expect(
      layout.sectors.every((sector) => sector.angle >= BAOBAB_MIN_ANGLE),
    ).toBe(true)
  })

  it('positions every sector midpoint strictly between its inner and outer radii', () => {
    const layout = buildBaobabRingsLayout(sampleView(), 'high')
    for (const sector of layout.sectors) {
      const dx = sector.midX - BAOBAB_CENTER
      const dy = sector.midY - BAOBAB_CENTER
      const radius = Math.hypot(dx, dy)
      expect(radius).toBeGreaterThan(sector.minRadius)
      expect(radius).toBeLessThan(sector.maxRadius)
    }
  })

  it('splits full 360-degree child rings into valid two-arc SVG paths', () => {
    const fullPath = describeAnnularSectorPath(
      230,
      230,
      60,
      120,
      -Math.PI / 2,
      Math.PI * 2,
    )
    const arcCommands = fullPath.match(/A /g) ?? []
    expect(arcCommands.length).toBe(4)
  })

  it('attenuates color across deeper rings and brightens highlighted sectors', () => {
    const parseRgb = (rgb: string): [number, number, number] => {
      const match = /^rgb\((\d+), (\d+), (\d+)\)$/.exec(rgb)
      if (match === null) throw new Error(`Invalid rgb color: ${rgb}`)
      return [Number(match[1]), Number(match[2]), Number(match[3])]
    }
    const depth1 = parseRgb(baobabItemColor(50, 1, 5, false).fill)
    const depth4 = parseRgb(baobabItemColor(50, 4, 5, false).fill)
    const highlighted = parseRgb(baobabItemColor(50, 4, 5, true).fill)

    expect(Math.max(...depth4)).toBeLessThan(Math.max(...depth1))
    expect(Math.max(...highlighted)).toBe(255)
  })
})
