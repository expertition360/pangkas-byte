export type CleanupReceiptOutcome = 'confirmed' | 'blocked' | 'unconfirmed'
export type RestoreState = 'idle' | 'pending' | 'success' | 'error'

export interface CleanupReceipt {
  moved: number
  bytes: number
  failures: Array<{ path: string; reason: string }>
  failureCount: number
  retryableFailures: number
  skipped: Array<{ path: string; reason: string }>
  skippedCount: number
  mode: 'trash' | 'permanent'
  attempted: number
  processed: number
  groupId: string | null
  outcome: CleanupReceiptOutcome
  incomplete: boolean
  incompleteReason: string | null
  warning: string | null
  retryUnavailableReason: string | null
  restoreState: RestoreState
  restoreCount: number | null
  restoreError: string | null
}

interface CleanupFailureReceiptInput {
  mode: CleanupReceipt['mode']
  attempted: number
  message: string
  outcome: Exclude<CleanupReceiptOutcome, 'confirmed'>
  previous?: CleanupReceipt | null
  retry?: boolean
}

export function cleanupFailureReceipt({
  mode,
  attempted,
  message,
  outcome,
  previous = null,
  retry = false,
}: CleanupFailureReceiptInput): CleanupReceipt {
  const incompleteReason =
    outcome === 'blocked'
      ? `Cleanup did not start: ${message}`
      : `The cleanup result could not be confirmed: ${message} Fresh results are required before another cleanup.`

  return {
    moved: previous?.moved ?? 0,
    bytes: previous?.bytes ?? 0,
    failures: previous === null ? [] : [...previous.failures],
    failureCount: previous?.failureCount ?? 0,
    retryableFailures: previous?.retryableFailures ?? 0,
    skipped: previous === null ? [] : [...previous.skipped],
    skippedCount: previous?.skippedCount ?? 0,
    mode,
    attempted: Math.max(previous?.attempted ?? 0, attempted),
    processed: previous?.processed ?? 0,
    groupId: previous?.groupId ?? null,
    outcome,
    incomplete: true,
    incompleteReason,
    warning: previous?.warning ?? null,
    retryUnavailableReason: retry ? `Retry unavailable: ${message}` : null,
    restoreState: previous?.restoreState ?? 'idle',
    restoreCount: previous?.restoreCount ?? null,
    restoreError: previous?.restoreError ?? null,
  }
}
