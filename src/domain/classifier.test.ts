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

  it('promotes uncategorized stale regenerable files in OS temp/cache locations via 5-signal heuristic', () => {
    const staleTmp = classifyItem(
      input({
        path: '/tmp/unknown-tool/dump.tmp',
        logicalBytes: 60 * 1024 * 1024,
        modifiedTime: ctx.nowEpochSecs - 45 * 86_400,
      }),
      ctx,
      pack,
    )
    expect(staleTmp.category).toBeUndefined()
    expect(staleTmp.verdict).toBe('safe')
    expect(staleTmp.score).toBeGreaterThanOrEqual(pack.promotionThreshold)
    expect(staleTmp.signals.some((s) => s.id === 'location')).toBe(true)
    expect(staleTmp.signals.some((s) => s.id === 'extension')).toBe(true)

    const staleHomeCache = classifyItem(
      input({
        path: '/Users/ada/Library/Caches/UnknownTool/old.log',
        logicalBytes: 60 * 1024 * 1024,
        modifiedTime: ctx.nowEpochSecs - 45 * 86_400,
      }),
      ctx,
      pack,
    )
    expect(staleHomeCache.verdict).toBe('safe')

    // Fresh or non-regenerable files in /tmp stay Review first.
    const freshTmp = classifyItem(
      input({
        path: '/tmp/unknown-tool/active.tmp',
        logicalBytes: 60 * 1024 * 1024,
        modifiedTime: ctx.nowEpochSecs - 3_600,
      }),
      ctx,
      pack,
    )
    expect(freshTmp.verdict).toBe('review')

    const staleUnknownExt = classifyItem(
      input({
        path: '/tmp/unknown-tool/archive.zip',
        logicalBytes: 60 * 1024 * 1024,
        modifiedTime: ctx.nowEpochSecs - 45 * 86_400,
      }),
      ctx,
      pack,
    )
    expect(staleUnknownExt.verdict).toBe('review')

    // Directories inside /tmp are never auto-promoted heuristically.
    const tmpDir = classifyItem(
      input({
        path: '/tmp/unknown-tool',
        logicalBytes: 500 * 1024 * 1024,
        modifiedTime: null,
        isDir: true,
      }),
      ctx,
      pack,
    )
    expect(tmpDir.verdict).toBe('review')
  })

  it('matches Linux system-absolute crash reports and expanded developer/browser categories', () => {
    const linuxCtx: ClassifyContext = {
      ...ctx,
      homePath: '/home/ada',
      platform: 'linux',
    }
    const coredump = classifyItem(
      input({
        path: '/var/lib/systemd/coredump/core.app.1000.zst',
        logicalBytes: 50 * 1024 * 1024,
        modifiedTime: ctx.nowEpochSecs - 100 * 86_400,
      }),
      linuxCtx,
      pack,
    )
    expect(coredump.category?.id).toBe('crash-reports')
    expect(coredump.verdict).toBe('review')

    const cargoRegistry = classifyItem(
      input({
        path: '/Users/ada/.cargo/registry/cache/index.crates.io/a.crate',
      }),
      ctx,
      pack,
    )
    expect(cargoRegistry.category?.id).toBe('cargo-registry-cache')
    expect(cargoRegistry.verdict).toBe('safe')

    const cargoGit = classifyItem(
      input({ path: '/Users/ada/.cargo/git/checkouts/repo/head' }),
      ctx,
      pack,
    )
    expect(cargoGit.category?.id).toBe('cargo-git-cache')
    expect(cargoGit.verdict).toBe('review')

    const bunCache = classifyItem(
      input({ path: '/Users/ada/.bun/install/cache/pkg.tgz' }),
      ctx,
      pack,
    )
    expect(bunCache.category?.id).toBe('bun-cache')
    expect(bunCache.verdict).toBe('safe')

    const homebrew = classifyItem(
      input({
        path: '/Users/ada/Library/Caches/Homebrew/downloads/foo.tar.gz',
      }),
      ctx,
      pack,
    )
    expect(homebrew.category?.id).toBe('homebrew-cache')
    expect(homebrew.verdict).toBe('safe')

    const gradle = classifyItem(
      input({ path: '/Users/ada/.gradle/caches/modules-2/files-2.1/x.jar' }),
      ctx,
      pack,
    )
    expect(gradle.category?.id).toBe('gradle-cache')
    expect(gradle.verdict).toBe('review')

    const thumbs = classifyItem(
      input({ path: '/home/ada/.cache/thumbnails/normal/hash.png' }),
      linuxCtx,
      pack,
    )
    expect(thumbs.category?.id).toBe('thumbnail-caches')
    expect(thumbs.ownerProcessNames).toEqual([])
    expect(thumbs.verdict).toBe('safe')

    // macOS ~/Library/QuickLook holds installed .qlgenerator plugins, not caches.
    const quickLookPlugin = classifyItem(
      input({
        path: '/Users/ada/Library/QuickLook/QLMarkdown.qlgenerator/Contents/Info.plist',
        logicalBytes: 500 * 1024 * 1024,
        modifiedTime: ctx.nowEpochSecs - 400 * 86_400,
      }),
      ctx,
      pack,
    )
    expect(quickLookPlugin.category).toBeUndefined()
    expect(quickLookPlugin.verdict).toBe('review')
    expect(
      quickLookPlugin.vetoes.some((v) => v.includes('personal folders')),
    ).toBe(true)

    // Windows Explorer folder contains locked databases and Explorer state, not safe cache.
    const winExplorer = classifyItem(
      input({
        path: 'C:\\Users\\ada\\AppData\\Local\\Microsoft\\Windows\\Explorer\\thumbcache_256.db',
        logicalBytes: 500 * 1024 * 1024,
        modifiedTime: ctx.nowEpochSecs - 400 * 86_400,
      }),
      { ...ctx, homePath: 'C:\\Users\\ada', platform: 'win32' },
      pack,
    )
    expect(winExplorer.category).toBeUndefined()
    expect(winExplorer.verdict).toBe('review')
  })

  it('protects credential stores and macOS/Windows app data without falsely blocking Windows dev folders', () => {
    for (const protectedPath of [
      '/Users/ada/Videos/clip.mp4',
      '/Users/ada/.config/gh/hosts.yml',
      '/Users/ada/.local/share/keyrings/login.keyring',
      '/Users/ada/.ssh/id_ed25519',
      '/Users/ada/.gnupg/private-keys-v1.d/key.key',
      '/Users/ada/.aws/credentials',
      '/Users/ada/.kube/config',
      '/Users/ada/Library/Keychains/login.keychain-db',
      '/Users/ada/Library/Containers/com.example.app/Data/state.db',
      '/Users/ada/Library/Preferences/com.apple.finder.plist',
      '/Users/ada/.Trash/old-note.txt',
    ]) {
      const receipt = classifyItem(
        input({
          path: protectedPath,
          logicalBytes: 500 * 1024 * 1024,
          modifiedTime: ctx.nowEpochSecs - 400 * 86_400,
        }),
        ctx,
        pack,
      )
      expect(receipt.verdict).toBe('review')
      expect(receipt.vetoes.some((v) => v.includes('personal folders'))).toBe(
        true,
      )
    }

    for (const volumeTrashPath of [
      '/Volumes/External/.Trashes/501/receipt.pdf',
      '/.Trashes/501/receipt.pdf',
    ]) {
      const receipt = classifyItem(
        input({
          path: volumeTrashPath,
          logicalBytes: 500 * 1024 * 1024,
          modifiedTime: ctx.nowEpochSecs - 400 * 86_400,
        }),
        ctx,
        pack,
      )
      expect(receipt.verdict).toBe('review')
      expect(receipt.vetoes.length).toBeGreaterThan(0)
    }

    const winCtx: ClassifyContext = {
      ...ctx,
      homePath: 'C:\\Users\\ada',
      platform: 'win32',
    }
    const winRecycle = classifyItem(
      input({ path: 'C:\\$Recycle.Bin\\S-1-5-21\\$R1234.zip' }),
      winCtx,
      pack,
    )
    expect(winRecycle.verdict).toBe('review')
    expect(winRecycle.vetoes.length).toBeGreaterThan(0)
    for (const winProtected of [
      'C:\\Users\\ada\\AppData\\Roaming\\Code\\User\\settings.json',
      'C:\\Users\\ada\\AppData\\Local\\Packages\\App\\LocalState\\db.sqlite',
      'C:\\Users\\ada\\AppData\\Local\\Microsoft\\Credentials\\cred',
    ]) {
      const receipt = classifyItem(input({ path: winProtected }), winCtx, pack)
      expect(receipt.verdict).toBe('review')
      expect(receipt.vetoes.some((v) => v.includes('personal folders'))).toBe(
        true,
      )
    }

    // Windows system roots protect Windows/ProgramData, but never Unix roots like C:\dev or D:\bin.
    const winProgramData = classifyItem(
      input({ path: 'C:\\ProgramData\\Microsoft\\Crypto\\key' }),
      winCtx,
      pack,
    )
    expect(
      winProgramData.vetoes.some((v) => v.includes('protected system')),
    ).toBe(true)

    for (const winUserDir of [
      'C:\\dev\\project\\dist\\bundle.js',
      'D:\\bin\\tool.exe',
      'D:\\Library\\assets\\model.glb',
    ]) {
      const receipt = classifyItem(input({ path: winUserDir }), winCtx, pack)
      expect(receipt.vetoes).toEqual([])
    }
  })

  it('vetoes promotion when an owning application is running', () => {
    const runningCtx: ClassifyContext = {
      ...ctx,
      runningProcessNames: ['Google Chrome', 'chrome.exe'],
    }
    const chromeCache = classifyItem(
      input({
        path: '/Users/ada/Library/Caches/Google/Chrome/Default/Cache/f_01',
      }),
      runningCtx,
      pack,
    )
    expect(chromeCache.verdict).toBe('review')
    expect(
      chromeCache.vetoes.some(
        (v) => v === 'owning application is running: Google Chrome, chrome',
      ),
    ).toBe(true)

    // Unrelated running apps do not block npm-cache.
    const npmCache = classifyItem(
      input({ path: '/Users/ada/.npm/_cacache/index.json' }),
      runningCtx,
      pack,
    )
    expect(npmCache.verdict).toBe('safe')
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
