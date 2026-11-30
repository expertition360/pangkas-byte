import type {
  ScanGateway,
  ScanProgress,
  ScanRequest,
  ScanSource,
} from '../domain/gateway'
import type { RefreshMode } from './scanner-shared'

export interface ResolveRefreshedScanSourceParams {
  gateway: Pick<ScanGateway, 'scan' | 'refreshAfterMutation'>
  request: ScanRequest
  preferIncremental: boolean
  isCancelled: () => boolean
  onModeChange: (mode: RefreshMode) => void
  onProgress: (snapshot: ScanProgress) => void
}

export interface ResolvedRefreshedScanSource {
  source: ScanSource
  mode: RefreshMode
}

/**
 * Resolve refreshed scan results after a cleanup or restore mutation.
 *
 * Attempts incremental subtree refresh when eligible and supported, checks for
 * cancellation/superseding before falling back to a full scan, and resets
 * progress cleanly before starting a full walk so the UI never shows stale
 * counts from an earlier scan.
 */
export async function resolveRefreshedScanSource(
  params: ResolveRefreshedScanSourceParams,
): Promise<ResolvedRefreshedScanSource | null> {
  const {
    gateway,
    request,
    preferIncremental,
    isCancelled,
    onModeChange,
    onProgress,
  } = params

  if (isCancelled()) return null

  const refreshAfterMutation = gateway.refreshAfterMutation
  if (preferIncremental && refreshAfterMutation !== undefined) {
    onModeChange('incremental')
    const incrementalSource = await refreshAfterMutation
      .call(gateway, request)
      .catch(() => null)
    if (isCancelled()) return null
    if (incrementalSource !== null) {
      return { source: incrementalSource, mode: 'incremental' }
    }
  }

  if (isCancelled()) return null
  onModeChange('full')
  onProgress({
    entriesSeen: 0,
    bytesSeen: 0,
    currentDir: request.target,
    phase: 'walking',
  })

  const fullSource = await gateway.scan(request, (snapshot) => {
    if (!isCancelled()) {
      onProgress(snapshot)
    }
  })
  if (isCancelled()) return null
  return { source: fullSource, mode: 'full' }
}
