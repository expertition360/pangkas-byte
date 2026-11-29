import { beforeEach, describe, expect, it, vi } from 'vitest'
import {
  resolveGateway,
  type CleanupSelectionRequest,
  type GatewayDependencies,
} from './gateway'
import {
  cancelScan as desktopCancel,
  startScan as desktopStart,
  type ProgressSnapshot,
  type ScanAdapterDependencies,
  type ScanOptionsWire,
} from './scan-adapter'

const invoke = vi.fn()
const isTauri = vi.fn()
const listen = vi.fn()
const scanDependencies = { invoke, listen } satisfies ScanAdapterDependencies
const startScan = vi.fn(
  (
    options: ScanOptionsWire,
    onProgress?: (snapshot: ProgressSnapshot) => void,
  ) => desktopStart(options, onProgress, scanDependencies),
)
const cancelScan = vi.fn(() => desktopCancel(scanDependencies))
const dependencies = {
  invoke,
  isTauri,
  startScan,
  cancelScan,
} satisfies GatewayDependencies

describe('desktop scan gateway', () => {
  beforeEach(() => {
    invoke.mockReset()
    isTauri.mockReset()
    startScan.mockClear()
    cancelScan.mockClear()
    isTauri.mockReturnValue(true)
    invoke.mockImplementation((command: string) => {
      if (command === 'get_system_info') {
        return Promise.resolve({
          home_path: '/Users/demo',
          platform: 'macos',
          now_epoch_secs: 1_700_000_000,
        })
      }
      if (command === 'execute_selection_cleanup') {
        return Promise.resolve({
          requested: 1,
          processed: 1,
          succeeded: 1,
          failure_count: 0,
          retryable_failures: 0,
          failures: [],
          skipped_count: 0,
          skipped: [],
          bytes_affected: 128,
          group_id: 'selection-native-1',
          incomplete: false,
          incomplete_reason: null,
          warning: null,
        })
      }
      if (command === 'retry_selection_cleanup') {
        return Promise.resolve({
          requested: 1,
          processed: 1,
          succeeded: 1,
          failure_count: 0,
          retryable_failures: 0,
          failures: [],
          skipped_count: 0,
          skipped: [],
          bytes_affected: 128,
          group_id: 'selection-native-1',
          incomplete: false,
          incomplete_reason: null,
          warning: null,
        })
      }
      return Promise.resolve({ scanId: 'native-scan-1', cancelled: false })
    })
  })

  it('returns a native scan source backed by the Rust result store', async () => {
    const gateway = await resolveGateway(dependencies)
    const source = await gateway.scan({
      target: '/Users/demo',
      staleDays: 90,
      largeMb: 100,
      retainAllFiles: false,
    })

    expect(gateway.kind).toBe('desktop')
    expect(source).toEqual({
      kind: 'native',
      handle: { scanId: 'native-scan-1', cancelled: false },
      systemInfo: {
        homePath: '/Users/demo',
        platform: 'darwin',
        nowEpochSecs: 1_700_000_000,
      },
    })
    expect(invoke).toHaveBeenNthCalledWith(1, 'get_system_info')
    expect(invoke).toHaveBeenNthCalledWith(2, 'get_system_info')
    expect(invoke).toHaveBeenNthCalledWith(
      3,
      'start_scan',
      expect.objectContaining({
        options: expect.objectContaining({
          target: '/Users/demo',
          stale_secs: 90 * 86_400,
          large_bytes: 100 * 1024 * 1024,
          home_path: '/Users/demo',
          now_epoch_secs: 1_700_000_000,
        }),
      }),
    )
  })

  it('routes compact cleanup selections without materializing item vectors', async () => {
    const gateway = await resolveGateway(dependencies)
    const request: CleanupSelectionRequest = {
      scanId: 'native-scan-1',
      selection: {
        matchingFilters: ['safe'],
        includedPaths: ['/Users/demo/.npm'],
        excludedPaths: [],
      },
      mode: 'trash',
    }

    await gateway.executeSelection(request)

    expect(invoke).toHaveBeenCalledWith('execute_selection_cleanup', {
      request: {
        scanId: request.scanId,
        selection: request.selection,
        mode: request.mode,
      },
    })
  })

  it('routes grouped cleanup retries through the nested native request', async () => {
    const gateway = await resolveGateway(dependencies)

    await gateway.retryFailed({
      scanId: 'native-scan-1',
      groupId: 'selection-native-1',
    })

    expect(invoke).toHaveBeenCalledWith('retry_selection_cleanup', {
      request: {
        scanId: 'native-scan-1',
        groupId: 'selection-native-1',
      },
    })
  })
})
