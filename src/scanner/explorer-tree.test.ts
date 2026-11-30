import { describe, expect, it } from 'vitest'
import {
  defaultExplorerViewForFilter,
  explorerListCacheIdentity,
  explorerListPageCacheKey,
  explorerTreeCacheIdentity,
  explorerTreePageCacheKey,
  relativeParentDisplay,
} from './explorer-tree'

describe('Explorer tree and list view helpers', () => {
  it('defaults All to Tree and targeted filters to flat List view', () => {
    expect(defaultExplorerViewForFilter('all')).toBe('tree')
    expect(defaultExplorerViewForFilter('safe')).toBe('list')
    expect(defaultExplorerViewForFilter('review')).toBe('list')
    expect(defaultExplorerViewForFilter('large')).toBe('list')
    expect(defaultExplorerViewForFilter('stale')).toBe('list')
  })

  it('normalizes expansion order but keeps scan, filter, and selection revisions distinct', () => {
    const first = explorerTreeCacheIdentity(
      'scan-a',
      'all',
      ['/Users/demo/Library', '/Users/demo/Developer'],
      4,
    )
    const reordered = explorerTreeCacheIdentity(
      'scan-a',
      'all',
      ['/Users/demo/Developer', '/Users/demo/Library', '/Users/demo/Library'],
      4,
    )

    expect(reordered).toBe(first)
    expect(
      explorerTreeCacheIdentity(
        'scan-b',
        'all',
        ['/Users/demo/Library', '/Users/demo/Developer'],
        4,
      ),
    ).not.toBe(first)
    expect(
      explorerTreeCacheIdentity(
        'scan-a',
        'safe',
        ['/Users/demo/Library', '/Users/demo/Developer'],
        4,
      ),
    ).not.toBe(first)
    expect(
      explorerTreeCacheIdentity(
        'scan-a',
        'all',
        ['/Users/demo/Library', '/Users/demo/Developer'],
        5,
      ),
    ).not.toBe(first)
  })

  it('keeps page identity inside the query identity for both Tree and List caches', () => {
    const treeIdentity = explorerTreeCacheIdentity('scan-a', 'all', [], 0)
    expect(explorerTreePageCacheKey(treeIdentity, 0)).not.toBe(
      explorerTreePageCacheKey(treeIdentity, 1),
    )

    const listIdentity = explorerListCacheIdentity('scan-a', 'safe')
    expect(listIdentity).not.toBe(explorerListCacheIdentity('scan-a', 'review'))
    expect(explorerListPageCacheKey(listIdentity, 0)).not.toBe(
      explorerListPageCacheKey(listIdentity, 1),
    )
  })

  it('computes compact relative parent locations on POSIX and Windows paths', () => {
    expect(
      relativeParentDisplay(
        '/Users/demo/Library/Developer/Xcode/DerivedData',
        '/Users/demo',
      ),
    ).toBe('Library/Developer/Xcode')
    expect(
      relativeParentDisplay('/Users/demo/.npm/_cacache', '/Users/demo'),
    ).toBe('.npm')
    expect(
      relativeParentDisplay('/Users/demo/Movies', '/Users/demo'),
    ).toBeNull()
    expect(relativeParentDisplay('/var/tmp/cache', '/')).toBe('var/tmp')
    expect(relativeParentDisplay('/tmp', '/')).toBeNull()
    expect(
      relativeParentDisplay(
        'C:\\Users\\demo\\AppData\\Local\\npm-cache',
        'C:\\Users\\demo',
      ),
    ).toBe('AppData\\Local')
    expect(
      relativeParentDisplay(
        'c:\\users\\demo\\AppData\\Local\\npm-cache',
        'C:\\Users\\demo',
      ),
    ).toBe('AppData\\Local')
    expect(relativeParentDisplay('C:\\Windows\\Temp\\item', 'C:\\')).toBe(
      'Windows\\Temp',
    )
    expect(relativeParentDisplay('C:\\Temp', 'C:\\')).toBeNull()
  })
})
