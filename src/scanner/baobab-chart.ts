/**
 * GNOME Baobab-inspired directory visualization layout and color math.
 *
 * Implements concentric rings (sunburst) geometry and Baobab's 6-stop
 * interpolated color wheel with depth attenuation, hover brightening, and
 * outer continuation arcs for deeper branches.
 */

import type {
  HierarchicalTreemapCell,
  HierarchicalTreemapView,
  TreemapDetail,
} from '../domain/hierarchical-treemap'

export type DirectoryChartMode = 'rings' | 'treemap'

/** GNOME Baobab's 6-color Adwaita spectrum (`baobab-chart.vala`). */
export const BAOBAB_CHART_COLORS: ReadonlyArray<
  readonly [number, number, number]
> = [
  [0xe0, 0x1b, 0x24], // Red
  [0xff, 0x78, 0x00], // Orange
  [0xf6, 0xd3, 0x2d], // Yellow
  [0x33, 0xd1, 0x7a], // Green
  [0x35, 0x84, 0xe4], // Blue
  [0x91, 0x41, 0xac], // Purple
]

/** Minimum arc angle in radians, matching Baobab's `ITEM_MIN_ANGLE`. */
export const BAOBAB_MIN_ANGLE = 0.03
/** Gap inset on outer continuation edge arcs, matching `EDGE_ANGLE`. */
const BAOBAB_EDGE_ANGLE = 0.008
/** Maximum depth shown in rings view, matching Baobab's `MAX_DEPTH`. */
export const BAOBAB_MAX_DEPTH = 5

export const BAOBAB_VIEWBOX_SIZE = 460
export const BAOBAB_CENTER = BAOBAB_VIEWBOX_SIZE / 2
const BAOBAB_OUTER_RADIUS = 200
const START_ANGLE = -Math.PI / 2
const FULL_CIRCLE = Math.PI * 2

export interface BaobabRingSector {
  cell: HierarchicalTreemapCell
  depth: number
  minRadius: number
  maxRadius: number
  startAngle: number
  angle: number
  continued: boolean
  pathData: string
  continuedArcData: string | null
  midX: number
  midY: number
  midPercentX: number
  midPercentY: number
  arcLength: number
  ringThickness: number
  showLabel: boolean
  colorPos: number
  shareOfRoot: number
}

export interface BaobabRingsLayout {
  viewBoxSize: number
  center: number
  centerRadius: number
  outerRadius: number
  maxDepth: number
  ringLevels: number
  sectors: BaobabRingSector[]
}

export function baobabRingsMaxDepth(detail: TreemapDetail): number {
  switch (detail) {
    case 'low':
      return 3
    case 'medium':
      return 4
    case 'high':
      return BAOBAB_MAX_DEPTH
  }
}

export interface BaobabColorSwatch {
  fill: string
  ink: string
}

function relativeLuminance(r: number, g: number, b: number): number {
  const toLinear = (channel: number): number => {
    const s = channel / 255
    return s <= 0.03928 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4
  }
  return 0.2126 * toLinear(r) + 0.7152 * toLinear(g) + 0.0722 * toLinear(b)
}

/**
 * Interpolate a Baobab color along the 0..200 cyclic spectrum with per-depth
 * attenuation and highlight brightness boost (`baobab-chart.vala`).
 */
export function baobabItemColor(
  relPosition: number,
  depth: number,
  maxDepth: number,
  highlighted: boolean,
): BaobabColorSwatch {
  const safeMaxDepth = Math.max(1, maxDepth)
  const wrapped = ((relPosition % 200) + 200) % 200
  const stopSpan = 200 / BAOBAB_CHART_COLORS.length
  const colorIndex = Math.floor(wrapped / stopSpan) % BAOBAB_CHART_COLORS.length
  const nextIndex = (colorIndex + 1) % BAOBAB_CHART_COLORS.length
  const ratio = (wrapped - colorIndex * stopSpan) / stopSpan

  const startColor = BAOBAB_CHART_COLORS[colorIndex]
  const endColor = BAOBAB_CHART_COLORS[nextIndex]
  const intensity = Math.max(
    0.55,
    1 - ((Math.max(1, depth) - 1) * 0.3) / safeMaxDepth,
  )

  let r = (startColor[0] + (endColor[0] - startColor[0]) * ratio) * intensity
  let g = (startColor[1] + (endColor[1] - startColor[1]) * ratio) * intensity
  let b = (startColor[2] + (endColor[2] - startColor[2]) * ratio) * intensity

  if (highlighted) {
    const maximum = Math.max(r, g, b, 1)
    r = Math.min(255, (r / maximum) * 255)
    g = Math.min(255, (g / maximum) * 255)
    b = Math.min(255, (b / maximum) * 255)
  }

  const red = Math.round(r)
  const green = Math.round(g)
  const blue = Math.round(b)
  const lum = relativeLuminance(red, green, blue)

  return {
    fill: `rgb(${red}, ${green}, ${blue})`,
    ink: lum > 0.36 ? '#111318' : '#ffffff',
  }
}

function polarPoint(
  cx: number,
  cy: number,
  radius: number,
  angle: number,
): [number, number] {
  return [cx + Math.cos(angle) * radius, cy + Math.sin(angle) * radius]
}

function roundCoord(value: number): string {
  return value.toFixed(2)
}

/** Describe an SVG annular sector, splitting full 360-degree rings into halves. */
export function describeAnnularSectorPath(
  cx: number,
  cy: number,
  minRadius: number,
  maxRadius: number,
  startAngle: number,
  angle: number,
): string {
  if (angle >= FULL_CIRCLE - 0.001) {
    const half = startAngle + Math.PI
    const [ox0, oy0] = polarPoint(cx, cy, maxRadius, startAngle)
    const [ox1, oy1] = polarPoint(cx, cy, maxRadius, half)
    const [ix0, iy0] = polarPoint(cx, cy, minRadius, startAngle)
    const [ix1, iy1] = polarPoint(cx, cy, minRadius, half)
    return [
      `M ${roundCoord(ox0)} ${roundCoord(oy0)}`,
      `A ${roundCoord(maxRadius)} ${roundCoord(maxRadius)} 0 1 1 ${roundCoord(ox1)} ${roundCoord(oy1)}`,
      `A ${roundCoord(maxRadius)} ${roundCoord(maxRadius)} 0 1 1 ${roundCoord(ox0)} ${roundCoord(oy0)}`,
      `M ${roundCoord(ix0)} ${roundCoord(iy0)}`,
      `A ${roundCoord(minRadius)} ${roundCoord(minRadius)} 0 1 0 ${roundCoord(ix1)} ${roundCoord(iy1)}`,
      `A ${roundCoord(minRadius)} ${roundCoord(minRadius)} 0 1 0 ${roundCoord(ix0)} ${roundCoord(iy0)}`,
      'Z',
    ].join(' ')
  }

  const endAngle = startAngle + angle
  const largeArc = angle > Math.PI ? 1 : 0
  const [ox0, oy0] = polarPoint(cx, cy, maxRadius, startAngle)
  const [ox1, oy1] = polarPoint(cx, cy, maxRadius, endAngle)
  const [ix1, iy1] = polarPoint(cx, cy, minRadius, endAngle)
  const [ix0, iy0] = polarPoint(cx, cy, minRadius, startAngle)

  return [
    `M ${roundCoord(ox0)} ${roundCoord(oy0)}`,
    `A ${roundCoord(maxRadius)} ${roundCoord(maxRadius)} 0 ${largeArc} 1 ${roundCoord(ox1)} ${roundCoord(oy1)}`,
    `L ${roundCoord(ix1)} ${roundCoord(iy1)}`,
    `A ${roundCoord(minRadius)} ${roundCoord(minRadius)} 0 ${largeArc} 0 ${roundCoord(ix0)} ${roundCoord(iy0)}`,
    'Z',
  ].join(' ')
}

/** Describe the outer continuation arc indicating unexpanded deeper children. */
export function describeOuterArcPath(
  cx: number,
  cy: number,
  radius: number,
  startAngle: number,
  angle: number,
): string | null {
  const usable = angle - BAOBAB_EDGE_ANGLE * 2
  if (usable <= 0.01) return null
  const a0 = startAngle + BAOBAB_EDGE_ANGLE
  if (usable >= FULL_CIRCLE - 0.02) {
    const half = a0 + Math.PI
    const [x0, y0] = polarPoint(cx, cy, radius, a0)
    const [x1, y1] = polarPoint(cx, cy, radius, half)
    return [
      `M ${roundCoord(x0)} ${roundCoord(y0)}`,
      `A ${roundCoord(radius)} ${roundCoord(radius)} 0 1 1 ${roundCoord(x1)} ${roundCoord(y1)}`,
      `A ${roundCoord(radius)} ${roundCoord(radius)} 0 1 1 ${roundCoord(x0)} ${roundCoord(y0)}`,
    ].join(' ')
  }
  const a1 = a0 + usable
  const largeArc = usable > Math.PI ? 1 : 0
  const [x0, y0] = polarPoint(cx, cy, radius, a0)
  const [x1, y1] = polarPoint(cx, cy, radius, a1)
  return `M ${roundCoord(x0)} ${roundCoord(y0)} A ${roundCoord(radius)} ${roundCoord(radius)} 0 ${largeArc} 1 ${roundCoord(x1)} ${roundCoord(y1)}`
}

interface PendingRingBranch {
  parentPath: string
  parentBytes: number
  depth: number
  startAngle: number
  angle: number
}

/**
 * Derive GNOME Baobab concentric ring sectors from the bounded hierarchical
 * directory snapshot shared across web and desktop backends.
 */
export function buildBaobabRingsLayout(
  view: HierarchicalTreemapView,
  detail: TreemapDetail,
): BaobabRingsLayout {
  const maxDepth = baobabRingsMaxDepth(detail)
  const childrenByParent = new Map<string, HierarchicalTreemapCell[]>()
  let deepestCell = 1

  for (const cell of view.cells) {
    if (cell.logicalBytes <= 0 || cell.depth > maxDepth) continue
    if (cell.depth > deepestCell) deepestCell = cell.depth
    const siblings = childrenByParent.get(cell.parentPath)
    if (siblings === undefined) {
      childrenByParent.set(cell.parentPath, [cell])
    } else {
      siblings.push(cell)
    }
  }

  for (const siblings of childrenByParent.values()) {
    siblings.sort((left, right) => right.logicalBytes - left.logicalBytes)
  }

  const ringLevels = Math.min(maxDepth, Math.max(2, deepestCell))
  const centerRadius = Math.round(
    Math.max(50, Math.min(68, BAOBAB_OUTER_RADIUS / (ringLevels + 1))),
  )
  const ringThickness = (BAOBAB_OUTER_RADIUS - centerRadius) / ringLevels
  const sectors: BaobabRingSector[] = []

  const queue: PendingRingBranch[] = [
    {
      parentPath: view.rootPath,
      parentBytes: view.logicalBytes,
      depth: 1,
      startAngle: START_ANGLE,
      angle: FULL_CIRCLE,
    },
  ]

  let head = 0
  while (head < queue.length) {
    const branch = queue[head]
    head += 1
    if (branch === undefined || branch.depth > ringLevels) continue

    const children = childrenByParent.get(branch.parentPath)
    if (children === undefined || children.length === 0) continue

    const childrenBytes = children.reduce(
      (sum, child) => sum + child.logicalBytes,
      0,
    )
    const denom = Math.max(branch.parentBytes, childrenBytes)
    if (denom <= 0) continue

    const minRadius = centerRadius + (branch.depth - 1) * ringThickness
    const maxRadius = minRadius + ringThickness
    const midRadius = (minRadius + maxRadius) / 2
    let cursor = branch.startAngle

    for (const child of children) {
      const sliceAngle = branch.angle * (child.logicalBytes / denom)
      if (sliceAngle < BAOBAB_MIN_ANGLE) continue

      const childStart = cursor
      cursor += sliceAngle

      const childChildren = childrenByParent.get(child.path)
      const hasVisibleChildren =
        branch.depth < ringLevels &&
        childChildren !== undefined &&
        childChildren.some(
          (grandchild) =>
            sliceAngle *
              (grandchild.logicalBytes / Math.max(child.logicalBytes, 1)) >=
            BAOBAB_MIN_ANGLE,
        )
      const continued =
        child.kind === 'dir' && child.hasChildren && !hasVisibleChildren

      const midAngle = childStart + sliceAngle / 2
      const [midX, midY] = polarPoint(
        BAOBAB_CENTER,
        BAOBAB_CENTER,
        midRadius,
        midAngle,
      )
      const normalizedOffset =
        (((childStart - START_ANGLE) % FULL_CIRCLE) + FULL_CIRCLE) % FULL_CIRCLE
      const colorPos = (normalizedOffset / Math.PI) * 99
      const arcLength = midRadius * sliceAngle

      sectors.push({
        cell: child,
        depth: branch.depth,
        minRadius,
        maxRadius,
        startAngle: childStart,
        angle: sliceAngle,
        continued,
        pathData: describeAnnularSectorPath(
          BAOBAB_CENTER,
          BAOBAB_CENTER,
          minRadius,
          maxRadius,
          childStart,
          sliceAngle,
        ),
        continuedArcData: continued
          ? describeOuterArcPath(
              BAOBAB_CENTER,
              BAOBAB_CENTER,
              maxRadius + 4.5,
              childStart,
              sliceAngle,
            )
          : null,
        midX,
        midY,
        midPercentX: (midX / BAOBAB_VIEWBOX_SIZE) * 100,
        midPercentY: (midY / BAOBAB_VIEWBOX_SIZE) * 100,
        arcLength,
        ringThickness,
        showLabel: arcLength >= 54 && ringThickness >= 24,
        colorPos,
        shareOfRoot:
          view.logicalBytes > 0
            ? (child.logicalBytes / view.logicalBytes) * 100
            : 0,
      })

      if (branch.depth < ringLevels && childChildren !== undefined) {
        queue.push({
          parentPath: child.path,
          parentBytes: child.logicalBytes,
          depth: branch.depth + 1,
          startAngle: childStart,
          angle: sliceAngle,
        })
      }
    }
  }

  return {
    viewBoxSize: BAOBAB_VIEWBOX_SIZE,
    center: BAOBAB_CENTER,
    centerRadius,
    outerRadius: BAOBAB_OUTER_RADIUS,
    maxDepth,
    ringLevels,
    sectors,
  }
}
