import { beforeEach, describe, expect, it, vi } from 'vitest'
import {
  isPermanentDeleteCancelledMessage,
  PERMANENT_DELETE_CANCELLED_MESSAGE,
  resolveGateway,
  type CleanupSelectionRequest,
  type GatewayDependencies,
  type TriageItem,
} from './gateway'
import {
  cancelScan as desktopCancel,
  refreshScanSubtrees as desktopRefreshScanSubtrees,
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
const refreshScanSubtrees = vi.fn((options: ScanOptionsWire) =>
  desktopRefreshScanSubtrees(options, scanDependencies),
)
const cancelScan = vi.fn(() => desktopCancel(scanDependencies))
const dependencies = {
  invoke,
  isTauri,
  startScan,
  refreshScanSubtrees,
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
      if (command === 'execute_deletion_batch') {
        return Promise.resolve({
          requested: 1,
          succeeded_count: 1,
          succeeded: [
            { path: '/Users/demo/.npm/cache.bin', logical_bytes: 128 },
          ],
          bytes_affected: 128,
          failure_count: 0,
          retryable_failures: 0,
          failures: [],
          skipped_count: 0,
          skipped: [],
          warning: null,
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
        sandboxed: false,
        grantedRoots: [],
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
      reviewToken: 'tok-selection-1',
    }

    await gateway.executeSelection(request)

    expect(invoke).toHaveBeenCalledWith('execute_selection_cleanup', {
      request: {
        scanId: request.scanId,
        selection: request.selection,
        mode: request.mode,
        reviewToken: 'tok-selection-1',
      },
    })
  })

  it('forwards review tokens for single-item cleanup batches and detects native permanent cancel', async () => {
    const gateway = await resolveGateway(dependencies)
    const item: TriageItem = {
      path: '/Users/demo/.npm/cache.bin',
      name: 'cache.bin',
      kind: 'file',
      deletionAuthorized: true,
      logicalBytes: 128,
      modifiedTime: null,
      receipt: {
        verdict: 'safe',
        score: 1,
        flags: { large: false, stale: false },
        signals: [],
        vetoes: [],
        ownerProcessNames: [],
      },
      categoryLabel: 'npm cache',
      costLine: '128 B recoverable',
      vetoes: [],
      ownerProcessNames: [],
      reviewToken: 'tok-item-1',
    }

    await gateway.executeBatch({
      scanId: 'native-scan-1',
      items: [item],
      mode: 'trash',
      reviewToken: item.reviewToken,
    })

    expect(invoke).toHaveBeenCalledWith('execute_deletion_batch', {
      request: {
        scan_id: 'native-scan-1',
        mode: 'trash',
        items: [{ path: item.path, kind: 'file' }],
        review_token: 'tok-item-1',
      },
    })

    invoke.mockImplementation((command: string) => {
      if (command === 'get_system_info') {
        return Promise.resolve({
          home_path: '/Users/demo',
          platform: 'macos',
          now_epoch_secs: 1_700_000_000,
        })
      }
      if (command === 'execute_selection_cleanup') {
        return Promise.reject(PERMANENT_DELETE_CANCELLED_MESSAGE)
      }
      return Promise.resolve(null)
    })

    await expect(
      gateway.executeSelection({
        scanId: 'native-scan-1',
        selection: {
          matchingFilters: ['safe'],
          includedPaths: ['/Users/demo/.npm'],
          excludedPaths: [],
        },
        mode: 'permanent',
        reviewToken: 'tok-selection-2',
      }),
    ).rejects.toThrow(PERMANENT_DELETE_CANCELLED_MESSAGE)
    expect(
      isPermanentDeleteCancelledMessage(
        `execute_selection_cleanup failed inside the Tauri boundary: ${PERMANENT_DELETE_CANCELLED_MESSAGE}`,
      ),
    ).toBe(true)
    expect(isPermanentDeleteCancelledMessage('permission denied')).toBe(false)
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

  it('uses refresh_scan_subtrees for incremental post-mutation refresh and handles null fallback', async () => {
    invoke.mockImplementation((command: string) => {
      if (command === 'get_system_info') {
        return Promise.resolve({
          home_path: '/Users/demo',
          platform: 'macos',
          now_epoch_secs: 1_700_000_000,
        })
      }
      if (command === 'refresh_scan_subtrees') {
        return Promise.resolve({ scanId: 'native-scan-2', cancelled: false })
      }
      return Promise.resolve(null)
    })

    const gateway = await resolveGateway(dependencies)
    const refreshed = await gateway.refreshAfterMutation?.({
      target: '/Users/demo',
      staleDays: 90,
      largeMb: 100,
      retainAllFiles: false,
    })
    expect(refreshed).toEqual({
      kind: 'native',
      handle: { scanId: 'native-scan-2', cancelled: false },
      systemInfo: {
        homePath: '/Users/demo',
        platform: 'darwin',
        nowEpochSecs: 1_700_000_000,
        sandboxed: false,
        grantedRoots: [],
      },
    })

    invoke.mockImplementation((command: string) => {
      if (command === 'get_system_info') {
        return Promise.resolve({
          home_path: '/Users/demo',
          platform: 'macos',
          now_epoch_secs: 1_700_000_000,
        })
      }
      return Promise.resolve(null)
    })
    const fallback = await gateway.refreshAfterMutation?.({
      target: '/Users/demo',
      staleDays: 90,
      largeMb: 100,
      retainAllFiles: false,
    })
    expect(fallback).toBeNull()
  })

  it('decodes macOS App Sandbox state and granted roots from get_system_info', async () => {
    invoke.mockImplementation((command: string) => {
      if (command === 'get_system_info') {
        return Promise.resolve({
          home_path: '/Users/demo',
          platform: 'macos',
          now_epoch_secs: 1_700_000_000,
          sandboxed: true,
          granted_roots: ['/Users/demo', '/Volumes/Archive'],
        })
      }
      return Promise.resolve(null)
    })

    const gateway = await resolveGateway(dependencies)
    const info = await gateway.systemInfo()
    expect(info).toEqual({
      homePath: '/Users/demo',
      platform: 'darwin',
      nowEpochSecs: 1_700_000_000,
      sandboxed: true,
      grantedRoots: ['/Users/demo', '/Volumes/Archive'],
    })
  })
})
