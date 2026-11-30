import { Effect } from 'effect'
import { beforeEach, describe, expect, it, vi } from 'vitest'

const mocks = vi.hoisted(() => ({
  invoke: vi.fn(),
  listen: vi.fn(),
  unsubscribe: vi.fn(),
}))

import {
  refreshScanSubtrees,
  ScanAdapterError,
  startScan,
  type ScanAdapterDependencies,
  type ScanOptionsWire,
} from './scan-adapter'

interface ProgressEventPayload {
  entries_seen: number
  bytes_seen: number
  current_dir: string
  phase: 'walking'
}

type ProgressListener = (event: { payload: ProgressEventPayload }) => void

const options: ScanOptionsWire = {
  target: '/Users/demo',
  stale_secs: 90 * 86_400,
  large_bytes: 100 * 1024 * 1024,
  preserve_prefixes: ['/Users/demo/.npm'],
  home_path: '/Users/demo',
  now_epoch_secs: 1_700_000_000,
}
const dependencies = {
  invoke: mocks.invoke,
  listen: mocks.listen,
} satisfies ScanAdapterDependencies

describe('scan adapter', () => {
  beforeEach(() => {
    mocks.invoke.mockReset()
    mocks.listen.mockReset()
    mocks.unsubscribe.mockReset()
    mocks.listen.mockResolvedValue(mocks.unsubscribe)
  })

  it('decodes the native handle and preserves progress listener cleanup', async () => {
    let progressListener: ProgressListener | undefined
    mocks.listen.mockImplementation(
      (_event: string, listener: ProgressListener) => {
        progressListener = listener
        return Promise.resolve(mocks.unsubscribe)
      },
    )
    mocks.invoke.mockImplementation(async () => {
      progressListener?.({
        payload: {
          entries_seen: 12,
          bytes_seen: 4_096,
          current_dir: '/Users/demo/.npm',
          phase: 'walking',
        },
      })
      return { scanId: 'native-scan-1', cancelled: false }
    })
    const progress: Array<{
      entriesSeen: number
      bytesSeen: number
      currentDir: string
      phase: string
    }> = []

    await expect(
      Effect.runPromise(
        startScan(options, (snapshot) => progress.push(snapshot), dependencies),
      ),
    ).resolves.toEqual({ scanId: 'native-scan-1', cancelled: false })

    expect(progress).toEqual([
      {
        entriesSeen: 12,
        bytesSeen: 4_096,
        currentDir: '/Users/demo/.npm',
        phase: 'walking',
      },
    ])
    expect(mocks.invoke).toHaveBeenCalledWith('start_scan', { options })
    expect(mocks.unsubscribe).toHaveBeenCalledOnce()
  })

  it('wraps malformed handles in ScanAdapterError', async () => {
    mocks.invoke.mockResolvedValue({ scanId: 42, cancelled: false })

    await expect(
      Effect.runPromise(startScan(options, undefined, dependencies)),
    ).rejects.toBeInstanceOf(ScanAdapterError)
  })

  it('includes the underlying Tauri error reason on start_scan failure', async () => {
    mocks.invoke.mockRejectedValue('not enough free space for scan metadata')

    await expect(
      Effect.runPromise(startScan(options, undefined, dependencies)),
    ).rejects.toThrow(
      'start_scan failed inside the Tauri boundary: not enough free space for scan metadata',
    )
  })

  it('decodes incremental subtree refresh handles and null fallback responses', async () => {
    mocks.invoke.mockResolvedValueOnce({
      scanId: 'native-scan-2',
      cancelled: false,
    })
    await expect(
      Effect.runPromise(refreshScanSubtrees(options, dependencies)),
    ).resolves.toEqual({ scanId: 'native-scan-2', cancelled: false })
    expect(mocks.invoke).toHaveBeenCalledWith('refresh_scan_subtrees', {
      options,
    })

    mocks.invoke.mockResolvedValueOnce(null)
    await expect(
      Effect.runPromise(refreshScanSubtrees(options, dependencies)),
    ).resolves.toBeNull()
  })
})
