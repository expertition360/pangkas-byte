import { describe, expect, it } from 'vitest'
import {
  EXPLORER_ROW_HEIGHT,
  EXPLORER_ROW_HEIGHT_COARSE,
  PHYSICAL_SCROLL_WINDOW_ROWS,
  getBoundedScrollEdgePosition,
  getBoundedScrollWindow,
  getVirtualRange,
  pageIndexForRow,
  parseCssPixelValue,
  rebaseBoundedScrollPosition,
  resolveExplorerRowHeight,
  setBoundedWindowValue,
} from './virtual-window'

describe('bounded continuous windows', () => {
  it('keeps DOM range small while preserving positions beyond one page', () => {
    const range = getVirtualRange(260, 150 * 88, 440, 88, 4)

    expect(range.start).toBe(146)
    expect(range.end).toBe(159)
    expect(range.offsetTop).toBe(146 * 88)
    expect(range.offsetBottom).toBe((260 - 159) * 88)
    expect(pageIndexForRow(150, 100)).toBe(1)
  })

  it('bounds retained windows while allowing backscroll cache hits', () => {
    let cache = new Map<string, number>()
    for (let index = 0; index < 5; index += 1) {
      cache = setBoundedWindowValue(cache, `page-${index}`, index, 3)
    }
    expect([...cache.keys()]).toEqual(['page-2', 'page-3', 'page-4'])
    cache = setBoundedWindowValue(cache, 'page-3', 30, 3)
    expect([...cache.keys()]).toEqual(['page-2', 'page-4', 'page-3'])
    expect(cache.get('page-3')).toBe(30)
  })

  it('keeps physical geometry bounded for very large result sets', () => {
    const window = getBoundedScrollWindow(10_000_000, 88)

    expect(window.physicalRows).toBe(PHYSICAL_SCROLL_WINDOW_ROWS)
    expect(window.physicalHeight).toBe(PHYSICAL_SCROLL_WINDOW_ROWS * 88)
    expect(window.logicalStart).toBe(0)
    expect(window.logicalEnd).toBe(PHYSICAL_SCROLL_WINDOW_ROWS)

    const end = getBoundedScrollEdgePosition(10_000_000, 88, 440, 'end')
    expect(end.logicalStart).toBe(10_000_000 - PHYSICAL_SCROLL_WINDOW_ROWS)
    expect(end.scrollTop).toBe(PHYSICAL_SCROLL_WINDOW_ROWS * 88 - 440)
  })

  it('rebases at either edge without moving the logical row under the viewport', () => {
    const beforeBottom = rebaseBoundedScrollPosition(
      10_000_000,
      88,
      4_096,
      PHYSICAL_SCROLL_WINDOW_ROWS * 88 - 440,
      440,
    )
    expect(beforeBottom.logicalStart).toBe(5_120)
    expect(beforeBottom.scrollTop).toBe(
      PHYSICAL_SCROLL_WINDOW_ROWS * 88 - 440 - 1_024 * 88,
    )
    expect(
      beforeBottom.logicalStart + Math.floor(beforeBottom.scrollTop / 88),
    ).toBe(4_096 + Math.floor((PHYSICAL_SCROLL_WINDOW_ROWS * 88 - 440) / 88))

    const beforeTop = rebaseBoundedScrollPosition(10_000_000, 88, 4_096, 0, 440)
    expect(beforeTop.logicalStart).toBe(3_072)
    expect(beforeTop.scrollTop).toBe(1_024 * 88)
    expect(beforeTop.logicalStart + Math.floor(beforeTop.scrollTop / 88)).toBe(
      4_096,
    )
  })

  it('does not oscillate when rebasing a small physical window', () => {
    const result = rebaseBoundedScrollPosition(100, 28, 10, 500, 400, 30)
    expect(result.scrollTop).toBeGreaterThanOrEqual(0)
    expect(result.logicalStart).toBeGreaterThanOrEqual(0)
  })

  it('provides reachable physical positions for Home and End', () => {
    expect(getBoundedScrollEdgePosition(10_000_000, 88, 440, 'start')).toEqual({
      logicalStart: 0,
      scrollTop: 0,
    })
    expect(getBoundedScrollEdgePosition(10_000_000, 88, 440, 'end')).toEqual({
      logicalStart: 10_000_000 - PHYSICAL_SCROLL_WINDOW_ROWS,
      scrollTop: PHYSICAL_SCROLL_WINDOW_ROWS * 88 - 440,
    })
  })

  it('rejects invalid virtual geometry instead of producing a broken spacer', () => {
    expect(() => getVirtualRange(100, 0, 400, 0)).toThrow(/positive/)
    expect(() => pageIndexForRow(-1, 100)).toThrow(/non-negative/)
  })
})

describe('compact Explorer row geometry', () => {
  it('parses the stylesheet row height and rejects unusable values', () => {
    expect(parseCssPixelValue(' 28px ')).toBe(28)
    expect(parseCssPixelValue('44px')).toBe(44)
    expect(parseCssPixelValue('28.5px')).toBe(28.5)
    expect(parseCssPixelValue('')).toBeNull()
    expect(parseCssPixelValue('auto')).toBeNull()
    expect(parseCssPixelValue('-4px')).toBeNull()
    expect(parseCssPixelValue('0px')).toBeNull()
  })

  it('agrees with the stylesheet value and falls back by pointer precision', () => {
    expect(resolveExplorerRowHeight('28px', false)).toBe(28)
    expect(resolveExplorerRowHeight('44px', false)).toBe(44)
    expect(resolveExplorerRowHeight(null, false)).toBe(EXPLORER_ROW_HEIGHT)
    expect(resolveExplorerRowHeight(undefined, true)).toBe(
      EXPLORER_ROW_HEIGHT_COARSE,
    )
    expect(resolveExplorerRowHeight('', true)).toBe(EXPLORER_ROW_HEIGHT_COARSE)
  })

  it('drives virtual offsets from the resolved row height', () => {
    const rowHeight = resolveExplorerRowHeight('28px', false)
    const range = getVirtualRange(
      100,
      14 * rowHeight,
      5 * rowHeight,
      rowHeight,
      0,
    )

    expect(range.start).toBe(14)
    expect(range.end).toBe(19)
    expect(range.offsetTop).toBe(14 * 28)
    expect(range.offsetBottom).toBe((100 - 19) * 28)
  })
})
