import { describe, expect, it } from 'vitest'
import {
  classifyItem,
  costLineFor,
  type ClassifyContext,
  type ClassificationInput,
} from './classifier'
import { DEFAULT_RULE_PACK_JSON, resolveRulePack } from './rule-pack'

const { pack } = resolveRulePack(DEFAULT_RULE_PACK_JSON)

const ctx: ClassifyContext = {
  homePath: '/Users/ada',
  platform: 'darwin',
  nowEpochSecs: 1_700_000_000,
  staleSecs: 90 * 86_400,
  largeBytes: 100 * 1024 * 1024, // 100 MB default line
}

function input(overrides: Partial<ClassificationInput>): ClassificationInput {
  return {
    path: '/Users/ada/file.txt',
    logicalBytes: 10,
    modifiedTime: ctx.nowEpochSecs - 3_600,
    isDir: false,
    ...overrides,
  }
}

describe('verdict classifier', () => {
  it('promotes a matched safe cache category even when small and fresh', () => {
    const receipt = classifyItem(
      input({ path: '/Users/ada/.npm/_cacache/index.json', logicalBytes: 12 }),
      ctx,
      pack,
    )
    expect(receipt.verdict).toBe('safe')
    expect(receipt.category?.id).toBe('npm-cache')
    expect(costLineFor(receipt, pack)).toContain('re-download')
  })

  it('vetoes cache-named files inside Documents (the trap case)', () => {
    const receipt = classifyItem(
      input({
        path: '/Users/ada/Documents/cache.dat',
        logicalBytes: 500 * 1024 * 1024, // huge — would score high on size alone
        modifiedTime: ctx.nowEpochSecs - 400 * 86_400, // ancient too
      }),
      ctx,
      pack,
    )
    expect(receipt.verdict).toBe('review')
    expect(receipt.vetoes.length).toBeGreaterThan(0)
    expect(receipt.vetoes.some((v) => v.includes('personal folders'))).toBe(
      true,
    )
  })

  it('flags Large at the threshold and Stale past it', () => {
    const large = classifyItem(
      input({ logicalBytes: ctx.largeBytes }),
      ctx,
      pack,
    )
    expect(large.flags.large).toBe(true)

    const stale = classifyItem(
      input({
        path: '/Users/ada/old.txt',
        logicalBytes: 10,
        modifiedTime: ctx.nowEpochSecs - 91 * 86_400,
      }),
      ctx,
      pack,
    )
    expect(stale.flags.stale).toBe(true)
    expect(stale.flags.large).toBe(false)
  })

  it('never promotes risky categories regardless of score', () => {
    const receipt = classifyItem(
      input({
        // A simulator device directory: risky category match.
        path: '/Users/ada/Library/Developer/CoreSimulator/Devices/A1',
        logicalBytes: 900 * 1024 * 1024,
        modifiedTime: ctx.nowEpochSecs - 200 * 86_400,
      }),
      ctx,
      pack,
    )
    expect(receipt.category?.rating).toBe('risky')
    expect(receipt.verdict).toBe('review')
  })

  it('applies the cloud-sync veto', () => {
    const receipt = classifyItem(
      input({
        path: '/Users/ada/Library/CloudStorage/Dropbox/stuff/cache.bin',
        logicalBytes: 10,
        modifiedTime: ctx.nowEpochSecs - 300 * 86_400,
      }),
      ctx,
      pack,
    )
    expect(receipt.verdict).toBe('review')
    expect(receipt.vetoes.some((v) => v.startsWith('inside a synced'))).toBe(
      true,
    )
  })

  it('scores crash reports as caution: review with a cost line', () => {
    const receipt = classifyItem(
      input({
        path: '/Users/ada/Library/Logs/DiagnosticReports/x.ips',
        logicalBytes: 5_000_000,
        modifiedTime: ctx.nowEpochSecs - 150 * 86_400,
      }),
      ctx,
      pack,
    )
    expect(receipt.verdict).toBe('review')
    const cost = costLineFor(receipt, pack)
    expect(cost).toContain('gone forever')
  })

  it('protects Windows Chrome profile data while allowing its cache subdirs', () => {
    const winCtx: ClassifyContext = {
      homePath: 'C:\\Users\\ada',
      platform: 'win32',
      nowEpochSecs: 1_700_000_000,
      staleSecs: 90 * 86_400,
      largeBytes: 100 * 1024 * 1024,
    }
    const bookmarks = classifyItem(
      input({
        path: 'C:\\Users\\ada\\AppData\\Local\\Google\\Chrome\\User Data\\Default\\Bookmarks',
      }),
      winCtx,
      pack,
    )
    expect(bookmarks.verdict).toBe('review')
    expect(bookmarks.category).toBeUndefined()

    const cache = classifyItem(
      input({
        path: 'C:\\Users\\ada\\AppData\\Local\\Google\\Chrome\\User Data\\Default\\Cache\\f_00001',
      }),
      winCtx,
      pack,
    )
    expect(cache.verdict).toBe('safe')
    expect(cache.category?.id).toBe('browser-chromium-cache')
  })

  it('vetoes parent-traversal segments, mixed-case macOS personal dirs, and Windows verbatim system paths', () => {
    const traversal = classifyItem(
      input({ path: '/Users/ada/.npm/../Documents/tax.pdf' }),
      ctx,
      pack,
    )
    expect(traversal.verdict).toBe('review')
    expect(traversal.vetoes.some((v) => v.includes('traversal'))).toBe(true)

    const mixedCaseMac = classifyItem(
      input({ path: '/Users/ada/documents/cache.dat' }),
      ctx,
      pack,
    )
    expect(mixedCaseMac.verdict).toBe('review')
    expect(
      mixedCaseMac.vetoes.some((v) => v.includes('personal folders')),
    ).toBe(true)

    const winSystem = classifyItem(
      input({ path: '\\\\?\\C:\\Windows\\System32\\cmd.exe' }),
      {
        ...ctx,
        homePath: 'C:\\Users\\ada',
        platform: 'win32',
      },
      pack,
    )
    expect(winSystem.verdict).toBe('review')
    expect(winSystem.vetoes.some((v) => v.includes('protected system'))).toBe(
      true,
    )
  })

  it('vetoes OneDrive corporate sync folders and iCloud Mobile Documents', () => {
    const oneDrive = classifyItem(
      input({ path: '/Users/ada/OneDrive - Acme Corp/notes.txt' }),
      ctx,
      pack,
    )
    expect(oneDrive.verdict).toBe('review')
    expect(oneDrive.vetoes.some((v) => v.includes('synced'))).toBe(true)

    const icloud = classifyItem(
      input({
        path: '/Users/ada/Library/Mobile Documents/com~apple~CloudDocs/doc.pdf',
      }),
      ctx,
      pack,
    )
    expect(icloud.verdict).toBe('review')
    expect(icloud.vetoes.some((v) => v.includes('synced'))).toBe(true)
  })

  it('flags Stale at the exact age threshold boundary', () => {
    const exactBoundary = classifyItem(
      input({
        path: '/Users/ada/exact-stale.txt',
        modifiedTime: ctx.nowEpochSecs - ctx.staleSecs,
      }),
      ctx,
      pack,
    )
    expect(exactBoundary.flags.stale).toBe(true)
  })

  it('keeps baseline personal and system vetoes in the conservative fallback pack', () => {
    const { pack: fallbackPack, usedFallback } = resolveRulePack('{invalid')
    expect(usedFallback).toBe(true)
    const doc = classifyItem(
      input({ path: '/Users/ada/Documents/contract.pdf' }),
      ctx,
      fallbackPack,
    )
    expect(doc.verdict).toBe('review')
    expect(doc.vetoes.some((v) => v.includes('personal folders'))).toBe(true)
  })
})

describe('rule pack resolution', () => {
  it('loads the shared embedded rule pack without fallback', () => {
    const resolved = resolveRulePack(DEFAULT_RULE_PACK_JSON)
    expect(resolved.usedFallback).toBe(false)
    expect(resolved.pack.version).toBe(1)
  })

  it('falls back conservatively on invalid data', () => {
    const { pack: fallbackPack, usedFallback } =
      resolveRulePack('{"version":"nope"}')
    expect(usedFallback).toBe(true)
    // Nothing can be promoted under the fallback.
    const receipt = classifyItem(
      input({ path: '/Users/ada/.npm/_cacache/x', logicalBytes: 999_999 }),
      ctx,
      fallbackPack,
    )
    expect(receipt.verdict).toBe('review')
  })

  it('rejects duplicate category ids', () => {
    // SAFETY: the fixture is our own embedded pack JSON, whose shape we own;
    // the cast only lets us append a duplicate before re-serializing.
    const parsed = JSON.parse(DEFAULT_RULE_PACK_JSON) as {
      categories: unknown[]
    }
    parsed.categories.push({
      id: 'npm-cache',
      label: 'dup',
      rating: 'safe',
      costLine: '',
      homeRelativePaths: ['.x'],
      ownerProcessNames: [],
    })
    const { usedFallback } = resolveRulePack(JSON.stringify(parsed))
    expect(usedFallback).toBe(true)
  })
})
