import { describe, expect, it, vi } from 'vitest'
import type {
  ScanProgress,
  ScanRequest,
  ScanSource,
  SystemInfo,
} from '../domain/gateway'
import { resolveRefreshedScanSource } from './refresh-source'
import type { RefreshMode } from './scanner-shared'

const SYSTEM_INFO: SystemInfo = {
  homePath: '/Users/demo',
  platform: 'darwin',
  nowEpochSecs: 1_700_000_000,
}

const REQUEST: ScanRequest = {
  target: '/Users/demo',
  staleDays: 90,
  largeMb: 100,
  retainAllFiles: false,
}

function nativeSource(scanId: string): ScanSource {
  return {
    kind: 'native',
    handle: { scanId, cancelled: false },
    systemInfo: SYSTEM_INFO,
  }
}

describe('resolveRefreshedScanSource', () => {
  it('does not launch a fallback full scan when aborted while incremental refresh is in flight', async () => {
    let resolveIncremental!: (value: ScanSource | null) => void
    const incrementalPromise = new Promise<ScanSource | null>((resolve) => {
      resolveIncremental = resolve
    })

    const refreshAfterMutation = vi.fn(() => incrementalPromise)
    const scan = vi.fn(() => Promise.resolve(nativeSource('should-not-run')))
    const modes: RefreshMode[] = []
    const progress: ScanProgress[] = []

    let cancelled = false
    const pending = resolveRefreshedScanSource({
      gateway: { scan, refreshAfterMutation },
      request: REQUEST,
      preferIncremental: true,
      isCancelled: () => cancelled,
      onModeChange: (mode) => modes.push(mode),
      onProgress: (snapshot) => progress.push(snapshot),
    })

    expect(refreshAfterMutation).toHaveBeenCalledTimes(1)
    expect(modes).toEqual(['incremental'])

    // User triggers a new scan or restore while refreshAfterMutation is in flight.
    cancelled = true
    resolveIncremental(null)

    const result = await pending
    expect(result).toBeNull()
    expect(scan).not.toHaveBeenCalled()
    expect(modes).toEqual(['incremental'])
    expect(progress).toEqual([])
  })

  it('does not launch a fallback full scan when aborted and incremental refresh rejects', async () => {
    let rejectIncremental!: (reason: Error) => void
    const incrementalPromise = new Promise<ScanSource | null>((_, reject) => {
      rejectIncremental = reject
    })

    const scan = vi.fn(() => Promise.resolve(nativeSource('should-not-run')))
    let cancelled = false
    const pending = resolveRefreshedScanSource({
      gateway: {
        scan,
        refreshAfterMutation: () => incrementalPromise,
      },
      request: REQUEST,
      preferIncremental: true,
      isCancelled: () => cancelled,
      onModeChange: () => undefined,
      onProgress: () => undefined,
    })

    cancelled = true
    rejectIncremental(new Error('refresh declined'))

    expect(await pending).toBeNull()
    expect(scan).not.toHaveBeenCalled()
  })

  it('uses the incremental source directly without invoking full scan when available', async () => {
    const refreshed = nativeSource('incremental-scan-2')
    const refreshAfterMutation = vi.fn(() => Promise.resolve(refreshed))
    const scan = vi.fn(() => Promise.resolve(nativeSource('full-scan')))
    const modes: RefreshMode[] = []
    const progress: ScanProgress[] = []

    const resolved = await resolveRefreshedScanSource({
      gateway: { scan, refreshAfterMutation },
      request: REQUEST,
      preferIncremental: true,
      isCancelled: () => false,
      onModeChange: (mode) => modes.push(mode),
      onProgress: (snapshot) => progress.push(snapshot),
    })

    expect(resolved).toEqual({ source: refreshed, mode: 'incremental' })
    expect(modes).toEqual(['incremental'])
    expect(scan).not.toHaveBeenCalled()
    expect(progress).toEqual([])
  })

  it('resets progress cleanly before falling back to a full scan when incremental declines', async () => {
    const full = nativeSource('full-scan-3')
    const modes: RefreshMode[] = []
    const progress: ScanProgress[] = []

    const resolved = await resolveRefreshedScanSource({
      gateway: {
        refreshAfterMutation: () => Promise.resolve(null),
        scan: async (_request, onProgress) => {
          onProgress?.({
            entriesSeen: 120,
            bytesSeen: 4_096,
            currentDir: '/Users/demo/.npm',
            phase: 'walking',
          })
          return full
        },
      },
      request: REQUEST,
      preferIncremental: true,
      isCancelled: () => false,
      onModeChange: (mode) => modes.push(mode),
      onProgress: (snapshot) => progress.push(snapshot),
    })

    expect(resolved).toEqual({ source: full, mode: 'full' })
    expect(modes).toEqual(['incremental', 'full'])
    expect(progress).toEqual([
      {
        entriesSeen: 0,
        bytesSeen: 0,
        currentDir: '/Users/demo',
        phase: 'walking',
      },
      {
        entriesSeen: 120,
        bytesSeen: 4_096,
        currentDir: '/Users/demo/.npm',
        phase: 'walking',
      },
    ])
  })

  it('skips incremental refresh when preferIncremental is false', async () => {
    const refreshAfterMutation = vi.fn(() =>
      Promise.resolve(nativeSource('unexpected-incremental')),
    )
    const full = nativeSource('full-only')
    const scan = vi.fn(() => Promise.resolve(full))
    const modes: RefreshMode[] = []

    const resolved = await resolveRefreshedScanSource({
      gateway: { scan, refreshAfterMutation },
      request: REQUEST,
      preferIncremental: false,
      isCancelled: () => false,
      onModeChange: (mode) => modes.push(mode),
      onProgress: () => undefined,
    })

    expect(resolved).toEqual({ source: full, mode: 'full' })
    expect(refreshAfterMutation).not.toHaveBeenCalled()
    expect(scan).toHaveBeenCalledTimes(1)
    expect(modes).toEqual(['full'])
  })
})
